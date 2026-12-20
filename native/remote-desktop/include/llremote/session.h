// llremote/session.h — 被控端会话控制器(授权门控 + 媒体泵 + 日志)。
//
// 与内核 remote 状态机的分工(方案 §5.2):
//   内核(Rust):配对校验、弹窗授权状态机、无人值守密码、能力协商、
//     序号/节流、信令编解码。产出 HostEvent::{RequestReceived,
//     SessionStarted, Input, SessionEnded, ...}。
//   本层(C++):把内核事件翻译成平台动作——授权前绝不启动截屏/
//     注入;会话期间常驻指示回调恒开;一键断开立即停泵停注入;
//     注入事件全量记操作日志;帧源→编码器→PacketSink 媒体泵。
//   接入层(各端原生 UI):弹窗、指示条 UI、WebRTC track/DataChannel,
//     把内核事件喂给本层,把本层回调(授权决定/断开)喂回内核。
//
// 纵深防御:即使内核已校验,本层对每条输入再查一遍
// 状态=Active、能力、权限、display_id、字段合法性与序号单调性,
// 任一不符丢弃并记日志(ViewOnly 会话的键鼠注入在此被挡下,
// 不依赖主控自觉,也不单靠内核一层)。
//
// 线程:本类非线程安全,由接入层单线程持有或外部加锁(与内核
// RemoteHost 同约定)。pump_once() 同步拉一帧;生产接入应在
// 独立媒体线程循环 pump,注入回调在该线程执行,UI 回调需自行切线程。
#pragma once

#include <cstdint>
#include <deque>
#include <functional>
#include <memory>
#include <string>
#include <vector>

#include "llremote/display_map.h"
#include "llremote/frame.h"
#include "llremote/injector.h"
#include "llremote/types.h"

namespace llremote {

enum class SessionState : uint8_t { Idle, PendingAuthorization, Active };

/// 待授权申请视图(对应内核 PendingRequest 的展示字段)。
/// 弹窗必须显示 peer_name + short_fingerprint + safety_code,
/// 信任锚是配对指纹,不是自报名字(见 remote.rs 信任模型)。
struct AuthorizationRequest {
  uint64_t request_id = 0;
  std::string peer_fingerprint;   // 传输层认证指纹(64 位小写 hex)
  std::string peer_name;          // 自报,仅展示
  std::string short_fingerprint;  // 内核 short_fingerprint()
  std::string safety_code;        // 内核 safety_code()
  Capability requested_capability = Capability::ViewOnly;
  Permissions requested_permissions;
  bool unattended = false;  // 无人值守免弹窗(内核已验密码证明)
  std::string reason;
};

/// 已授权会话(对应内核 SessionInfo + 授予结果)。
struct AuthorizedSession {
  uint64_t session_id = 0;
  std::string peer_fingerprint;
  std::string peer_name;
  std::string safety_code;
  Capability granted_capability = Capability::ViewOnly;
  Permissions granted_permissions;
  bool unattended = false;
};

enum class LogKind : uint8_t {
  RequestReceived,
  RequestRejected,
  SessionStarted,
  SessionEnded,
  InputInjected,
  InputDropped,
  CaptureError,
  IndicatorShown,
  IndicatorHidden,
};

const char* log_kind_name(LogKind k);

/// 操作日志条目。不含剪贴板/文本内容,但含按键码,按敏感数据保管。
struct LogEntry {
  int64_t ts_ms = 0;
  uint64_t session_id = 0;  // 0 = 无会话(申请阶段)
  std::string peer_fingerprint;
  LogKind kind = LogKind::RequestReceived;
  std::string detail;
};

struct SessionCallbacks {
  /// 新申请到达:UI 弹窗。决定经 authorize()/reject() 回报;
  /// unattended=true 时内核已授权,接入层应直接 authorize() 不弹窗。
  std::function<void(const AuthorizationRequest&)> on_authorization_request;
  /// 常驻指示:会话期间 visible=true 恒定,UI 必须醒目显示并提供
  /// 一键断开按钮(调用 disconnect())。断开后 visible=false。
  std::function<void(bool visible, const AuthorizedSession&)> on_indicator;
  /// 编码包出口(接入层推 WebRTC 视频轨)。
  std::function<void(const EncodedPacket&)> on_packet;
  /// 标注指针/画线出口:UI 覆盖层绘制,不经注入器
  /// (ViewOnly 看屏指导的核心通道,注入器此时根本不启动)。
  /// 未设置时标注回退到注入器(桌面实现可拒绝)。
  std::function<void(const Annotation&, const std::optional<ResolvedPoint>&)>
      on_annotation;
  /// 日志镜像(落盘);内存日志同时保留,可 drain_log() 排空。
  std::function<void(const LogEntry&)> on_log;
};

struct SessionStats {
  uint64_t frames_captured = 0;
  uint64_t frames_timeout = 0;
  uint64_t packets_emitted = 0;
  uint64_t inputs_injected = 0;
  uint64_t inputs_dropped = 0;
};

class SessionController {
 public:
  /// frame_source / encoder / injector 任一可为 nullptr:
  /// 无帧源 = 只注入不看屏(不应出现在桌面被控,仅骨架降级);
  /// 无注入器时 granted 必须为 ViewOnly,否则 authorize 失败。
  /// layout 为被控本机显示器布局(原点在此);为空时坐标事件
  /// 按"平台未声明"处理:不解析像素,注入器收到 nullopt 自行决定
  /// (桌面实现应拒绝,见 injector.h)。
  SessionController(std::unique_ptr<FrameSource> frame_source,
                    std::unique_ptr<Encoder> encoder,
                    std::unique_ptr<InputInjector> injector,
                    DisplayLayout layout, SessionCallbacks callbacks);
  ~SessionController();

  SessionController(const SessionController&) = delete;
  SessionController& operator=(const SessionController&) = delete;

  /// 注入时钟(毫秒),便于确定性自测;默认系统时间。
  void set_clock(std::function<int64_t()> clock_ms) { clock_ = std::move(clock_ms); }
  void set_encoder_config(EncoderConfig cfg) { encoder_cfg_ = cfg; }
  void set_log_cap(size_t cap) { log_cap_ = cap == 0 ? 1 : cap; }

  SessionState state() const { return state_; }
  const AuthorizedSession* active_session() const {
    return state_ == SessionState::Active ? &session_ : nullptr;
  }
  const AuthorizationRequest* pending_request() const {
    return state_ == SessionState::PendingAuthorization ? &pending_ : nullptr;
  }
  const SessionStats& stats() const { return stats_; }
  const std::deque<LogEntry>& log() const { return log_; }
  uint64_t log_dropped_count() const { return log_dropped_; }
  std::vector<LogEntry> drain_log();

  /// 内核 HostEvent::RequestReceived → 本层进入待授权。
  /// 非 Idle 时返回 false(忙,接入层回内核 Busy 拒绝)。
  /// 此阶段不启动截屏/注入,不显示常驻指示(弹窗由回调驱动)。
  bool on_request(const AuthorizationRequest& req);

  /// 被控用户点"允许"(或无人值守内核已授权)→ 启动截屏/编码/注入,
  /// 显示常驻指示。任一平台组件启动失败则回滚到 Idle 并记日志,
  /// 返回 false,接入层须通知内核结束会话,不得半开。
  bool authorize(const AuthorizedSession& session);
  /// 被控用户点"拒绝"。
  bool reject(const std::string& reason);
  /// 一键断开(被控用户/取消配对/全局熔断共用):立即停泵、停注入、
  /// 隐藏指示、记日志。Pending 阶段调用 = 拒绝申请。幂等。
  void disconnect(const std::string& reason);
  /// 内核 HostEvent::SessionEnded(对端断开/空闲超时等)。
  void on_peer_ended(const std::string& reason) { disconnect(reason); }

  /// 内核 HostEvent::Input → 门控后注入。seq 为会话内单调序号
  /// (从 1 起,指针类与可靠类分开跟踪,与内核同口径)。
  /// 返回 true = 已注入;false = 已丢弃(原因进日志)。
  bool on_input(uint64_t seq, const InputEvent& event);

  /// 媒体泵单步:拉一帧 → 编码 → on_packet。仅 Active 时工作。
  /// 返回 false 表示无包产出(超时/缓冲/未激活);采集 Error 时
  /// 记日志并自动 disconnect(画面源死了不留半开会话)。
  bool pump_once(bool force_keyframe = false);

  /// 应用 QoS 策略(llcore remote_media::VideoQos 输出)到编码器:
  /// 在线改码率/帧率。仅 Active 时工作;编码器不支持在线改
  /// (set_bitrate_bps/set_fps 返回 false)时返回 false,接入层
  /// 据此决定是否重开编码器(重开必须强制关键帧)。
  bool apply_qos(uint32_t bitrate_bps, uint32_t fps);
  /// 请求下一帧关键帧(丢帧恢复/对端关键帧请求)。仅 Active。
  void request_keyframe();

 private:
  void append_log(LogKind kind, std::string detail);
  void teardown(const std::string& reason, LogKind kind);
  int64_t now_ms() const;

  std::unique_ptr<FrameSource> frame_source_;
  std::unique_ptr<Encoder> encoder_;
  std::unique_ptr<InputInjector> injector_;
  DisplayLayout layout_;
  SessionCallbacks cb_;
  EncoderConfig encoder_cfg_;
  std::function<int64_t()> clock_;

  SessionState state_ = SessionState::Idle;
  AuthorizationRequest pending_;
  AuthorizedSession session_;
  uint64_t last_pointer_seq_ = 0;
  uint64_t last_reliable_seq_ = 0;
  bool indicator_visible_ = false;
  bool pipeline_started_ = false;

  std::deque<LogEntry> log_;
  size_t log_cap_ = 100000;  // 与内核 DEFAULT_LOG_CAP 一致
  uint64_t log_dropped_ = 0;
  SessionStats stats_;
};

}  // namespace llremote
