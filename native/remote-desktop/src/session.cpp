#include "llremote/session.h"

#include <chrono>
#include <utility>

namespace llremote {

const char* log_kind_name(LogKind k) {
  switch (k) {
    case LogKind::RequestReceived: return "request_received";
    case LogKind::RequestRejected: return "request_rejected";
    case LogKind::SessionStarted: return "session_started";
    case LogKind::SessionEnded: return "session_ended";
    case LogKind::InputInjected: return "input_injected";
    case LogKind::InputDropped: return "input_dropped";
    case LogKind::CaptureError: return "capture_error";
    case LogKind::IndicatorShown: return "indicator_shown";
    case LogKind::IndicatorHidden: return "indicator_hidden";
  }
  return "unknown";
}

SessionController::SessionController(std::unique_ptr<FrameSource> frame_source,
                                     std::unique_ptr<Encoder> encoder,
                                     std::unique_ptr<InputInjector> injector,
                                     DisplayLayout layout,
                                     SessionCallbacks callbacks)
    : frame_source_(std::move(frame_source)),
      encoder_(std::move(encoder)),
      injector_(std::move(injector)),
      layout_(std::move(layout)),
      cb_(std::move(callbacks)) {}

SessionController::~SessionController() {
  if (state_ != SessionState::Idle) teardown("controller_destroyed", LogKind::SessionEnded);
}

int64_t SessionController::now_ms() const {
  if (clock_) return clock_();
  return std::chrono::duration_cast<std::chrono::milliseconds>(
             std::chrono::system_clock::now().time_since_epoch())
      .count();
}

void SessionController::append_log(LogKind kind, std::string detail) {
  LogEntry e;
  e.ts_ms = now_ms();
  e.session_id = state_ == SessionState::Active ? session_.session_id : 0;
  e.peer_fingerprint = state_ == SessionState::Active
                           ? session_.peer_fingerprint
                           : pending_.peer_fingerprint;
  e.kind = kind;
  e.detail = std::move(detail);
  if (log_.size() >= log_cap_) {
    log_.pop_front();
    ++log_dropped_;
  }
  log_.push_back(e);
  if (cb_.on_log) cb_.on_log(e);
}

std::vector<LogEntry> SessionController::drain_log() {
  std::vector<LogEntry> out(log_.begin(), log_.end());
  log_.clear();
  log_dropped_ = 0;
  return out;
}

bool SessionController::on_request(const AuthorizationRequest& req) {
  if (state_ != SessionState::Idle) return false;
  pending_ = req;
  state_ = SessionState::PendingAuthorization;
  append_log(LogKind::RequestReceived,
             "from " + req.peer_name + " safety=" + req.safety_code +
                 " cap=" + capability_name(req.requested_capability) +
                 (req.unattended ? " unattended" : " interactive"));
  if (cb_.on_authorization_request) cb_.on_authorization_request(req);
  return true;
}

bool SessionController::authorize(const AuthorizedSession& session) {
  if (state_ != SessionState::PendingAuthorization) return false;
  if (session.granted_capability != Capability::ViewOnly && !injector_) {
    append_log(LogKind::RequestRejected,
               "granted input capability but no injector available");
    state_ = SessionState::Idle;
    pending_ = AuthorizationRequest{};
    return false;
  }
  if (injector_ && session.granted_capability > injector_->capability()) {
    append_log(LogKind::RequestRejected,
               std::string("granted capability exceeds injector capability: ") +
                   capability_name(session.granted_capability) + " > " +
                   capability_name(injector_->capability()));
    state_ = SessionState::Idle;
    pending_ = AuthorizationRequest{};
    return false;
  }

  // 先启动全部平台组件,任一失败整体回滚,不留半开会话。
  auto rollback = [&](const std::string& why) {
    if (frame_source_) frame_source_->stop();
    if (encoder_) encoder_->close();
    if (injector_) injector_->stop();
    append_log(LogKind::RequestRejected, "pipeline start failed: " + why);
    state_ = SessionState::Idle;
    pending_ = AuthorizationRequest{};
    return false;
  };
  if (frame_source_ && !frame_source_->start())
    return rollback("frame source: " + frame_source_->last_error());
  if (encoder_) {
    EncoderConfig cfg = encoder_cfg_;
    if (cfg.width == 0 || cfg.height == 0) {
      if (const DisplayRect* p = layout_.primary()) {
        cfg.width = p->info.width_px;
        cfg.height = p->info.height_px;
      }
    }
    if (!encoder_->open(cfg)) return rollback("encoder: " + encoder_->last_error());
  }
  if (injector_ && session.granted_capability != Capability::ViewOnly &&
      !injector_->start())
    return rollback("injector: " + injector_->last_error());

  session_ = session;
  state_ = SessionState::Active;
  pipeline_started_ = true;
  last_pointer_seq_ = 0;
  last_reliable_seq_ = 0;
  append_log(LogKind::SessionStarted,
             "peer=" + session.peer_name +
                 " cap=" + capability_name(session.granted_capability) +
                 " perms=" + std::to_string(session.granted_permissions.bits) +
                 (session.unattended ? " unattended" : ""));
  indicator_visible_ = true;
  append_log(LogKind::IndicatorShown, "resident indicator on");
  if (cb_.on_indicator) cb_.on_indicator(true, session_);
  pending_ = AuthorizationRequest{};
  return true;
}

bool SessionController::reject(const std::string& reason) {
  if (state_ != SessionState::PendingAuthorization) return false;
  append_log(LogKind::RequestRejected, reason);
  state_ = SessionState::Idle;
  pending_ = AuthorizationRequest{};
  return true;
}

void SessionController::teardown(const std::string& reason, LogKind kind) {
  if (pipeline_started_) {
    if (frame_source_) frame_source_->stop();
    if (encoder_) encoder_->close();
    if (injector_) injector_->stop();
    pipeline_started_ = false;
  }
  if (indicator_visible_) {
    indicator_visible_ = false;
    append_log(LogKind::IndicatorHidden, "resident indicator off");
    if (cb_.on_indicator) cb_.on_indicator(false, session_);
  }
  append_log(kind, reason);
  state_ = SessionState::Idle;
  pending_ = AuthorizationRequest{};
  session_ = AuthorizedSession{};
}

void SessionController::disconnect(const std::string& reason) {
  if (state_ == SessionState::Idle) return;
  if (state_ == SessionState::PendingAuthorization) {
    reject(reason);
    return;
  }
  teardown(reason, LogKind::SessionEnded);
}

bool SessionController::on_input(uint64_t seq, const InputEvent& event) {
  auto drop = [&](const std::string& why) {
    ++stats_.inputs_dropped;
    append_log(LogKind::InputDropped, log_summary(event) + " dropped: " + why);
    return false;
  };
  if (state_ != SessionState::Active) return drop("no active session (authorization gate)");
  if (seq == 0) return drop("seq must be nonzero");
  if (std::string err = validate_event(event); !err.empty()) return drop(err);
  if (requires_input_capability(event) &&
      !allows_input(session_.granted_capability))
    return drop("view-only session forbids input injection");
  if (uint8_t need = required_permission(event);
      need != 0 && !session_.granted_permissions.contains(need))
    return drop("permission not granted");
  // 序号单调性:指针类与可靠类分开跟踪(与内核同口径),
  // 重放/过期包丢弃,不推进水位。
  uint64_t& watermark = is_pointer_class(event) ? last_pointer_seq_ : last_reliable_seq_;
  if (seq <= watermark) return drop("stale or replayed seq");

  std::optional<ResolvedPoint> point;
  if (int32_t did = event_display_id(event); did >= 0 && !layout_.empty()) {
    uint32_t x = 0, y = 0;
    // 坐标类事件取 x/y(其余事件 did<0,不会走到这里)。
    if (const auto* m = std::get_if<MouseMove>(&event)) { x = m->x; y = m->y; }
    else if (const auto* m = std::get_if<MouseButtonEvent>(&event)) { x = m->x; y = m->y; }
    else if (const auto* m = std::get_if<Wheel>(&event)) { x = m->x; y = m->y; }
    else if (const auto* m = std::get_if<FileDrag>(&event)) { x = m->x; y = m->y; }
    else if (const auto* m = std::get_if<Annotation>(&event)) { x = m->x; y = m->y; }
    point = layout_.resolve(static_cast<uint16_t>(did), x, y);
    if (!point) return drop("unknown display_id or coordinate out of range");
  }

  if (const auto* ann = std::get_if<Annotation>(&event);
      ann && cb_.on_annotation) {
    cb_.on_annotation(*ann, point);
    watermark = seq;
    ++stats_.inputs_injected;
    append_log(LogKind::InputInjected, log_summary(event));
    return true;
  }
  if (!injector_) return drop("no injector");
  if (!injector_->inject(event, point))
    return drop("injector refused: " + injector_->last_error());
  watermark = seq;
  ++stats_.inputs_injected;
  append_log(LogKind::InputInjected, log_summary(event));
  return true;
}

bool SessionController::pump_once(bool force_keyframe) {
  if (state_ != SessionState::Active || !frame_source_ || !encoder_) return false;
  Frame frame;
  switch (frame_source_->capture(&frame)) {
    case CaptureResult::Timeout:
      ++stats_.frames_timeout;
      return false;
    case CaptureResult::Unavailable:
    case CaptureResult::Error: {
      std::string why = frame_source_->last_error();
      append_log(LogKind::CaptureError, why);
      teardown("capture failed: " + why, LogKind::SessionEnded);
      return false;
    }
    case CaptureResult::Ok:
      break;
  }
  ++stats_.frames_captured;
  auto packet = encoder_->encode(frame, force_keyframe);
  if (!packet) return false;
  ++stats_.packets_emitted;
  if (cb_.on_packet) cb_.on_packet(*packet);
  return true;
}

bool SessionController::apply_qos(uint32_t bitrate_bps, uint32_t fps) {
  if (state_ != SessionState::Active || !encoder_) return false;
  bool ok = encoder_->set_bitrate_bps(bitrate_bps);
  ok = encoder_->set_fps(fps) && ok;
  encoder_cfg_.bitrate_bps = bitrate_bps;
  encoder_cfg_.fps = fps;
  return ok;
}

void SessionController::request_keyframe() {
  if (state_ != SessionState::Active || !encoder_) return;
  encoder_->request_keyframe();
}

}  // namespace llremote
