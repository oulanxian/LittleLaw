#include "webrtc_sessions.h"

#include <QDateTime>
#include <QJsonDocument>
#include <QDebug>
#include <QTimer>

#include <cstdint>

#include "engine.h"
#include "llrtc_peer.h"
#include "mf_h264.h"

namespace {
constexpr int kConnectTimeoutMs = 8000;
constexpr int kDisconnectGraceMs = 3000;
const QString kInputLabel = QStringLiteral("ll-input");
const QString kPointerLabel = QStringLiteral("ll-pointer");
// 发送 codec 定版:Windows MF H264(对齐 iOS 主控期望,
// 不依赖未打包的 libvpx.dll);Linux libvpx VP8 软编
// (发行版系统库)。offer 偏好由 llwebrtc 按
// sendVideoCodec 排第一(h264/vp8/vp9 全列)。
#ifdef _WIN32
const QString kSendVideoCodec = QStringLiteral("h264");
#else
const QString kSendVideoCodec = QStringLiteral("vp8");
#endif
} // namespace

struct WebRtcSessions::RemoteSession {
  QString peerId;
  QString role; // host / controller
  LlRtcPeer *peer = nullptr;
  bool connected = false;
  bool gotVideo = false;
  bool failed = false;
  bool i420UnsupportedLogged = false;
  // WebRTC 视频首帧是否真投递成功(状态/诊断用)。
  bool hostVideoSent = false;
  int encodeFailStreak = 0;
  int sendFailStreak = 0;
  int noOutputStreak = 0;
  QTimer *watchdog = nullptr;
  QTimer *disconnectGrace = nullptr;
};

struct WebRtcSessions::CallSession {
  qint64 generation = -1;
  QString peerId;
  LlRtcPeer *peer = nullptr;
  bool connected = false;
  bool mediaFallback = false;
  bool videoSent = false;
  int encodeFailStreak = 0;
  int sendFailStreak = 0;
  QTimer *watchdog = nullptr;
};

WebRtcSessions::WebRtcSessions(Engine *engine, QObject *parent)
    : QObject(parent), engine_(engine) {}

WebRtcSessions::~WebRtcSessions() {
  stopRemote(QStringLiteral("析构"));
  stopCall(QStringLiteral("析构"));
}

void WebRtcSessions::setRemoteStatus(const QString &text) {
  if (remoteStatus_ == text)
    return;
  remoteStatus_ = text;
  emit statusChanged();
}

void WebRtcSessions::setCallStatus(const QString &text) {
  if (callStatus_ == text)
    return;
  callStatus_ = text;
  emit statusChanged();
}

bool WebRtcSessions::remoteWebRtcActive() const {
  return remote_ != nullptr && remote_->connected && !remote_->failed;
}

bool WebRtcSessions::callWebRtcConnected() const {
  return call_ != nullptr && call_->connected && !call_->mediaFallback;
}

QJsonArray WebRtcSessions::fetchIceServers(const QString &scene) {
  QString err;
  const QJsonObject outcome =
      engine_->call(QStringLiteral("webrtc.iceServers"), {}, &err);
  if (!err.isEmpty()) {
    emit logMessage(
        QStringLiteral("%1 ICE 服务器取不到(%2),以空数组建连"
                       "(仅 host 候选,公网可能连不通)")
            .arg(scene, err));
    return {};
  }
  QJsonArray servers = outcome.value(QStringLiteral("iceServers")).toArray();
  if (servers.isEmpty())
    servers = outcome.value(QStringLiteral("result"))
                  .toObject()
                  .value(QStringLiteral("iceServers"))
                  .toArray();
  if (servers.isEmpty())
    servers = outcome.value(QStringLiteral("servers")).toArray();
  if (servers.isEmpty()) {
    emit logMessage(QStringLiteral(
        "%1 ICE 服务器为空,以空数组建连(仅 host 候选,公网可能连不通)")
                        .arg(scene));
  } else {
    emit logMessage(QStringLiteral("%1 ICE 服务器 %2 组")
                        .arg(scene)
                        .arg(servers.size()));
  }
  return servers;
}

// ---------------------------------------------------------------- 远控

void WebRtcSessions::syncRemote(const QString &state, const QString &role,
                                const QString &peerId,
                                bool publicHostActive) {
  const bool active = state == QStringLiteral("active") &&
                      !peerId.isEmpty() &&
                      (role == QStringLiteral("host") ||
                       role == QStringLiteral("controller"));
  if (!active) {
    if (publicHostActive && remote_ == nullptr) {
      setRemoteStatus(QStringLiteral(
          "公网临时协助暂无 WebRTC 画面:信令需配对会话,"
          "远控画面只走 WebRTC(无 JPEG 回退)"));
    } else if (!publicHostActive &&
               remoteStatus_.startsWith(QStringLiteral("公网"))) {
      setRemoteStatus(QString());
    }
    stopRemote(QStringLiteral("会话结束"));
    return;
  }
  if (remote_ != nullptr && remote_->peerId == peerId &&
      remote_->role == role)
    return; // 已在尝试/已连通/已失败,本会话内不重试
  stopRemote(QStringLiteral("会话切换"));
  auto *session = new RemoteSession;
  session->peerId = peerId;
  session->role = role;
  remote_ = session;
  startRemotePeer(session);
}

void WebRtcSessions::startRemotePeer(RemoteSession *session) {
  LlRtcPeer::Config config;
  config.iceServers = fetchIceServers(QStringLiteral("远控"));
  config.dataChannels = true;
  if (session->role == QStringLiteral("host")) {
    // Windows MF H264 / Linux VP8 软编(见 kSendVideoCodec);
    // 编码不可用时 onCaptureImage 明确报错,不回退 JPEG。
    config.sendVideoCodec = kSendVideoCodec;
    config.recvVideo = false;
  } else {
    config.sendVideoCodec = QStringLiteral("none");
    config.recvVideo = true;
    config.decodeVp8 = true;
  }
  auto *peer = new LlRtcPeer(this);
  session->peer = peer;
  connect(peer, &LlRtcPeer::eventReceived, this,
          [this, session](const QJsonObject &event) {
            onRemoteEvent(session, event);
          });
  connect(peer, &LlRtcPeer::mediaReceived, this,
          [this, session](int kind, int codec, bool keyframe, int width,
                          int height, const QByteArray &data) {
            onRemoteMedia(session, kind, codec, keyframe, width, height,
                          data);
          });
  QString err;
  if (!peer->create(config, &err)) {
    failRemote(session, QStringLiteral("WebRTC 不可用:%1").arg(err));
    return;
  }
  setRemoteStatus(session->role == QStringLiteral("host")
                      ? QStringLiteral("WebRTC 建连中(被控发 offer)…")
                      : QStringLiteral("WebRTC 建连中(等待对方 offer)…"));
  emit logMessage(QStringLiteral("远控 WebRTC 建连中(role=%1)")
                      .arg(session->role));
  session->watchdog = new QTimer(this);
  session->watchdog->setSingleShot(true);
  connect(session->watchdog, &QTimer::timeout, this, [this, session] {
    if (remote_ == session && !session->connected && !session->failed)
      failRemote(session,
                     QStringLiteral("8 秒内未连通(ICE 候选不通或对端未响应)"));
  });
  session->watchdog->start(kConnectTimeoutMs);

  if (session->role == QStringLiteral("host")) {
    QString offerErr;
    const QString offer = peer->createOffer(&offerErr);
    if (offer.isEmpty()) {
      failRemote(session,
                     QStringLiteral("createOffer 失败:%1").arg(offerErr));
      return;
    }
    sendRemoteSignal(session, QStringLiteral("remote.webrtcOffer"),
                     QJsonObject{{QStringLiteral("sdp"), offer}});
  }
  // 补放 PC 建好前到达的信令。
  const QVector<QJsonObject> pending = pendingRemoteSignals_;
  pendingRemoteSignals_.clear();
  for (const QJsonObject &event : pending) {
    if (event.value(QStringLiteral("peerId")).toString() ==
        session->peerId)
      handleRemoteSignal(event);
  }
}

void WebRtcSessions::sendRemoteSignal(RemoteSession *session,
                                      const QString &method,
                                      const QJsonObject &fields,
                                      int attempt) {
  if (remote_ != session || session->failed)
    return;
  QString err;
  engine_->call(method, fields, &err);
  if (err.isEmpty())
    return;
  // 会话刚建立时 facade 可能还没认活动会话,短重试;
  // 仍失败如实日志,8 秒看门狗触发回退。
  if (attempt < 5) {
    QTimer::singleShot(500, this, [this, session, method, fields, attempt] {
      sendRemoteSignal(session, method, fields, attempt + 1);
    });
  } else {
    emit logMessage(
        QStringLiteral("远控 WebRTC 信令 %1 未发出:%2").arg(method, err));
  }
}

void WebRtcSessions::onRemoteEvent(RemoteSession *session,
                                   const QJsonObject &event) {
  if (remote_ != session)
    return;
  const QString type = event.value(QStringLiteral("type")).toString();
  if (type == QStringLiteral("iceCandidate")) {
    const QString candidate =
        event.value(QStringLiteral("candidate")).toString();
    if (candidate.isEmpty())
      return;
    QJsonObject fields{{QStringLiteral("candidate"), candidate}};
    const QJsonValue mid = event.value(QStringLiteral("sdpMid"));
    if (mid.isString() && !mid.toString().isEmpty())
      fields.insert(QStringLiteral("sdpMid"), mid);
    const QJsonValue mline = event.value(QStringLiteral("sdpMLineIndex"));
    if (mline.isDouble())
      fields.insert(QStringLiteral("sdpMLineIndex"), mline);
    sendRemoteSignal(session, QStringLiteral("remote.webrtcIce"), fields);
  } else if (type == QStringLiteral("iceComplete")) {
    sendRemoteSignal(session, QStringLiteral("remote.webrtcIceComplete"),
                     {});
  } else if (type == QStringLiteral("connectionState")) {
    const QString state = event.value(QStringLiteral("state")).toString();
    emit logMessage(QStringLiteral("远控 WebRTC 连接状态:%1").arg(state));
    if (state == QStringLiteral("connected")) {
      if (session->disconnectGrace != nullptr)
        session->disconnectGrace->stop();
      if (!session->connected) {
        session->connected = true;
        if (session->watchdog != nullptr)
          session->watchdog->stop();
        setRemoteStatus(
            session->role == QStringLiteral("host")
                ? QStringLiteral("WebRTC 已连通 · %1 编码传输中"
                                 "(等待首帧投递)")
                      .arg(kSendVideoCodec.toUpper())
                : QStringLiteral("WebRTC 已连通 · 等待首帧画面…"));
        if (session->role == QStringLiteral("host") &&
            remoteEncoder_ != nullptr)
          remoteEncoder_->requestKeyframe();
        if (session->role == QStringLiteral("controller")) {
          QTimer::singleShot(kConnectTimeoutMs, this, [this, session] {
            if (remote_ == session && session->connected &&
                !session->gotVideo && !session->failed)
              failRemote(session,
                             QStringLiteral("WebRTC 已连通但 8 秒无画面帧"));
          });
        }
      }
    } else if (state == QStringLiteral("disconnected")) {
      if (session->connected && !session->failed) {
        if (session->disconnectGrace == nullptr) {
          session->disconnectGrace = new QTimer(this);
          session->disconnectGrace->setSingleShot(true);
          connect(session->disconnectGrace, &QTimer::timeout, this,
                  [this, session] {
                    if (remote_ == session && !session->failed)
                      failRemote(
                          session,
                          QStringLiteral("WebRTC 连接中断(disconnected)"));
                  });
        }
        session->disconnectGrace->start(kDisconnectGraceMs);
      }
    } else if (state == QStringLiteral("failed") ||
               state == QStringLiteral("closed")) {
      if (!session->failed)
        failRemote(session,
                       QStringLiteral("WebRTC 连接%1").arg(state));
    }
  } else if (type == QStringLiteral("dataChannel")) {
    const QString label = event.value(QStringLiteral("label")).toString();
    const QByteArray data = QByteArray::fromBase64(
        event.value(QStringLiteral("dataBase64")).toString().toLatin1());
    if (label != kInputLabel && label != kPointerLabel) {
      qDebug() << "远控 DataChannel 未知 label" << label;
      return;
    }
    const QJsonObject input = QJsonDocument::fromJson(data).object();
    if (input.isEmpty()) {
      emit logMessage(QStringLiteral("DataChannel 输入事件解析失败,已丢弃"));
      return;
    }
    if (session->role != QStringLiteral("host"))
      return;
    if (input.value(QStringLiteral("kind")).toString() ==
        QStringLiteral("fallbackRequest")) {
      // 旧版对端请求 JPEG 回退:已删除该功能,明确忽略并
      // 记录,画面继续只走 WebRTC。
      emit logMessage(QStringLiteral(
          "对方请求 JPEG 回退:该功能已删除,忽略(画面只走 WebRTC)"));
      return;
    }
    emit inputReceived(input);
  } else if (type == QStringLiteral("track")) {
    emit logMessage(QStringLiteral("远控 WebRTC 收到远端轨道:%1/%2")
                        .arg(event.value(QStringLiteral("kind")).toString(),
                             event.value(QStringLiteral("codec")).toString()));
  } else if (type == QStringLiteral("error")) {
    emit logMessage(QStringLiteral("远控 WebRTC 提示:%1")
                        .arg(event.value(QStringLiteral("message"))
                                 .toString()));
  }
}

void WebRtcSessions::onRemoteMedia(RemoteSession *session, int kind,
                                   int codec, bool /*keyframe*/, int width,
                                   int height, const QByteArray &data) {
  if (remote_ != session || session->failed)
    return;
  if (kind == 2) { // I420(VP8/VP9 软解)
    const QImage image = i420ToImage(data, width, height);
    if (image.isNull())
      return;
    if (!session->gotVideo) {
      session->gotVideo = true;
      setRemoteStatus(QStringLiteral("WebRTC 已连通 · 画面传输中"));
      emit logMessage(QStringLiteral("远控 WebRTC 首帧到达"));
    }
    emit remoteFrameReady(image);
    return;
  }
  if (kind != 0)
    return;
  if (codec != 0) {
    // VP8/VP9 样本后紧随 I420(decodeVp8),样本丢弃;
    // libvpx 缺失无 I420 时 8 秒无画面看门狗报错。
    return;
  }
  // H264 编码样本:Windows MF 硬解;Linux 无解码器时
  // 明确失败报错(远控画面只走 WebRTC,无 JPEG 回退)。
#ifdef _WIN32
  if (remoteDecoder_ == nullptr) {
    remoteDecoder_ = new MfH264Decoder;
    const QString error = remoteDecoder_->start(
        width > 0 ? width : 1280, height > 0 ? height : 720);
    if (!error.isEmpty()) {
      failRemote(session,
                 QStringLiteral("H264 硬解不可用:%1").arg(error));
      return;
    }
  }
  QImage image;
  const QString error = remoteDecoder_->feed(data, &image);
  if (!error.isEmpty()) {
    failRemote(session,
               QStringLiteral("H264 硬解出错:%1").arg(error));
    return;
  }
  if (!image.isNull()) {
    if (!session->gotVideo) {
      session->gotVideo = true;
      setRemoteStatus(QStringLiteral("WebRTC 已连通 · H264 硬解画面中"));
      emit logMessage(QStringLiteral("远控 WebRTC 首帧到达"));
    }
    emit remoteFrameReady(image);
  }
#else
  Q_UNUSED(width);
  Q_UNUSED(height);
  failRemote(session,
             QStringLiteral("对方 H264 画面本机无解码器"
                            "(Linux 未接 H264 解码)"));
#endif
}

void WebRtcSessions::handleRemoteSignal(const QJsonObject &event) {
  const QString type = event.value(QStringLiteral("type")).toString();
  if (type == QStringLiteral("remoteWebRtcDropped")) {
    emit logMessage(QStringLiteral("远控 WebRTC 信令被内核丢弃:%1")
                        .arg(event.value(QStringLiteral("message"))
                                 .toString(QStringLiteral("原因未知"))));
    return;
  }
  RemoteSession *session = remote_;
  if (session == nullptr || session->peer == nullptr ||
      session->peerId !=
          event.value(QStringLiteral("peerId")).toString()) {
    if (pendingRemoteSignals_.size() < 64)
      pendingRemoteSignals_.push_back(event);
    return;
  }
  if (session->failed)
    return;
  LlRtcPeer *peer = session->peer;
  QString err;
  if (type == QStringLiteral("remoteWebRtcOffer")) {
    if (session->role != QStringLiteral("controller"))
      return;
    if (!peer->setRemoteDescription(
            event.value(QStringLiteral("sdp")).toString(), true, &err)) {
      failRemote(session,
                     QStringLiteral("setRemoteDescription(offer) 失败:%1")
                         .arg(err));
      return;
    }
    const QString answer = peer->createAnswer(&err);
    if (answer.isEmpty()) {
      failRemote(session,
                     QStringLiteral("createAnswer 失败:%1").arg(err));
      return;
    }
    sendRemoteSignal(session, QStringLiteral("remote.webrtcAnswer"),
                     QJsonObject{{QStringLiteral("sdp"), answer}});
  } else if (type == QStringLiteral("remoteWebRtcAnswer")) {
    if (session->role != QStringLiteral("host"))
      return;
    if (!peer->setRemoteDescription(
            event.value(QStringLiteral("sdp")).toString(), false, &err))
      failRemote(session,
                     QStringLiteral("setRemoteDescription(answer) 失败:%1")
                         .arg(err));
  } else if (type == QStringLiteral("remoteWebRtcIce")) {
    peer->addIceCandidate(
        event.value(QStringLiteral("candidate")).toString(),
        event.value(QStringLiteral("sdpMid")).toString(),
        event.value(QStringLiteral("sdpMLineIndex")).toInt(-1));
  } else if (type == QStringLiteral("remoteWebRtcBye")) {
    const QString reason =
        event.value(QStringLiteral("reason")).toString();
    failRemote(session,
                   QStringLiteral("对方已关闭 WebRTC%1")
                       .arg(reason.isEmpty()
                                ? QString()
                                : QStringLiteral(":") + reason),
                   /*sendBye=*/false);
  }
}

void WebRtcSessions::failRemote(RemoteSession *session,
                                    const QString &reason, bool sendBye) {
  if (remote_ != session || session->failed)
    return;
  session->failed = true;
  session->connected = false;
  if (session->watchdog != nullptr)
    session->watchdog->stop();
  if (session->disconnectGrace != nullptr)
    session->disconnectGrace->stop();
  if (remoteEncoder_ != nullptr) {
    remoteEncoder_->stop();
    delete remoteEncoder_;
    remoteEncoder_ = nullptr;
  }
#ifdef _WIN32
  if (remoteDecoder_ != nullptr) {
    remoteDecoder_->stop();
    delete remoteDecoder_;
    remoteDecoder_ = nullptr;
  }
#endif
  // 远控画面只走 WebRTC:失败即明确诊断上屏,不回退 JPEG。
  setRemoteStatus(QStringLiteral("远控画面不可用:%1").arg(reason));
  emit logMessage(
      QStringLiteral("远控 WebRTC 失败(无 JPEG 回退):%1").arg(reason));
  if (sendBye) {
    QString err;
    engine_->call(QStringLiteral("remote.webrtcBye"),
                  QJsonObject{{QStringLiteral("reason"), reason}}, &err);
  }
  if (session->peer != nullptr) {
    session->peer->close();
    session->peer->deleteLater();
    session->peer = nullptr;
  }
}

void WebRtcSessions::stopRemote(const QString &reason) {
  pendingRemoteSignals_.clear();
  RemoteSession *session = remote_;
  if (session == nullptr)
    return;
  remote_ = nullptr;
  if (session->watchdog != nullptr)
    session->watchdog->deleteLater();
  if (session->disconnectGrace != nullptr)
    session->disconnectGrace->deleteLater();
  if (session->peer != nullptr) {
    session->peer->close();
    session->peer->deleteLater();
  }
  if (remoteEncoder_ != nullptr) {
    remoteEncoder_->stop();
    delete remoteEncoder_;
    remoteEncoder_ = nullptr;
  }
#ifdef _WIN32
  if (remoteDecoder_ != nullptr) {
    remoteDecoder_->stop();
    delete remoteDecoder_;
    remoteDecoder_ = nullptr;
  }
#endif
  if (!remoteStatus_.startsWith(QStringLiteral("公网")))
    setRemoteStatus(QString());
  delete session;
  qDebug() << "远控 WebRTC 会话停止:" << reason;
}

bool WebRtcSessions::onCaptureImage(const QImage &image,
                                    int durationMs) {
  RemoteSession *session = remote_;
  if (session == nullptr || session->role != QStringLiteral("host") ||
      session->failed ||
      session->peer == nullptr)
    return false;
  int width = 0, height = 0;
  const QByteArray i420 = imageToI420(image, &width, &height);
  if (i420.isEmpty())
    return false;
#ifdef _WIN32
  // Windows:MF H264 编码 -> sendVideo(codec=0)。不再走
  // libvpx VP8(安装包未带 libvpx.dll,恒 UNSUPPORTED)。
  if (remoteEncoder_ == nullptr) {
    remoteEncoder_ = new MfH264Encoder;
    const int fps = durationMs > 0 ? qBound(1, 1000 / durationMs, 30)
                                   : 10;
    const QString error =
        remoteEncoder_->start(width, height, fps, 0);
    if (!error.isEmpty()) {
      failRemote(session,
                     QStringLiteral("MF H264 编码不可用:%1").arg(error));
      return false;
    }
    emit logMessage(QStringLiteral("远控 H264 编码后端:%1")
                        .arg(remoteEncoder_->backendName()));
  }
  QByteArray annexB;
  bool keyframe = false;
  const QString encodeError = remoteEncoder_->encodeI420(
      i420, width, height, durationMs, &annexB, &keyframe);
  if (!encodeError.isEmpty()) {
    if (++session->encodeFailStreak >= 3)
      failRemote(
          session,
          QStringLiteral("MF H264 编码连续失败:%1").arg(encodeError));
    return false;
  }
  session->encodeFailStreak = 0;
  if (annexB.isEmpty()) {
    // 异步硬件 MFT 缓冲中;连通后长期无输出(>约 6 秒)
    // 判定后端假死,明确失败报错。
    if (session->connected && !session->hostVideoSent &&
        ++session->noOutputStreak > 60)
      failRemote(session,
                     QStringLiteral("MF H264 编码器连通后长期无输出"));
    return false;
  }
  session->noOutputStreak = 0;
  QString err;
  if (session->peer->sendVideo(0, annexB, durationMs, &err)) {
    session->sendFailStreak = 0;
    if (!session->hostVideoSent) {
      session->hostVideoSent = true;
      setRemoteStatus(
          QStringLiteral("WebRTC 已连通 · H264 画面传输中(%1)")
              .arg(remoteEncoder_->backendName()));
      emit logMessage(
          QStringLiteral("远控 WebRTC 首帧已投递"));
    }
    return true;
  }
  // rc=-2:协商未完成(建连期正常)或协商结果不是
  // H264(对端只支持 VP8 等)。连通后持续失败判定
  // codec 不符并明确报错,不无限 0 帧。
  if (session->connected && ++session->sendFailStreak > 50)
    failRemote(
        session,
        QStringLiteral("H264 帧持续投递失败(协商 codec 可能不符):%1")
            .arg(err));
  return false;
#else
  QString err;
  if (!session->peer->sendVideoI420(i420, width, height, durationMs,
                                    &err)) {
    // 协商未完成(STATE)是建连期正常丢帧;UNSUPPORTED
    // (libvpx 缺失/codec 不符)是真不可用,回退并标注。
    if (err.contains(QStringLiteral("rc=-4")) &&
        !session->i420UnsupportedLogged) {
      session->i420UnsupportedLogged = true;
      failRemote(session,
                     QStringLiteral("VP8 软编不可用(libvpx 缺失):%1")
                         .arg(err));
    }
    return false;
  }
  if (!session->hostVideoSent) {
    session->hostVideoSent = true;
    emit logMessage(
        QStringLiteral("远控 WebRTC 首帧已投递"));
  }
  return true;
#endif
}

bool WebRtcSessions::sendRemoteInput(const QJsonObject &event) {
  RemoteSession *session = remote_;
  // WebRTC 失败时 failRemote 已关 PC(peer=null),输入
  // 落回信令通道;画面无回退,状态已明确报错。
  if (session == nullptr ||
      session->role != QStringLiteral("controller") ||
      !session->connected || session->peer == nullptr)
    return false;
  const QString label =
      event.value(QStringLiteral("kind")).toString() ==
              QStringLiteral("pointerMove")
          ? kPointerLabel
          : kInputLabel;
  return session->peer->sendData(
      label, QJsonDocument(event).toJson(QJsonDocument::Compact));
}

// ---------------------------------------------------------------- 通话

void WebRtcSessions::syncCall(const QString &state, bool cameraOff) {
  callCameraOff_ = cameraOff;
  if (state == QStringLiteral("idle") ||
      state == QStringLiteral("ended"))
    stopCall(QStringLiteral("通话结束"));
}

void WebRtcSessions::handleCallOutcome(const QJsonObject &outcome) {
  const QJsonArray actions =
      outcome.value(QStringLiteral("actions")).toArray();
  if (!actions.isEmpty())
    handleCallActions(actions);
}

void WebRtcSessions::handleCallActions(const QJsonArray &actions) {
  for (const QJsonValue &value : actions) {
    const QJsonObject action = value.toObject();
    if (action.value(QStringLiteral("purpose"))
            .toString(QStringLiteral("call")) != QStringLiteral("call"))
      continue;
    const qint64 generation =
        action.value(QStringLiteral("generation")).toVariant().toLongLong();
    const QString type = action.value(QStringLiteral("type")).toString();
    if (type == QStringLiteral("createPeerConnection")) {
      startCallPeer(generation,
                    action.value(QStringLiteral("peerId")).toString());
      continue;
    }
    CallSession *session = call_;
    if (session == nullptr || session->generation != generation)
      continue;
    if (type == QStringLiteral("closePeerConnection")) {
      stopCall(QStringLiteral("内核要求关闭 PC"));
    } else if (type == QStringLiteral("createOffer") ||
               type == QStringLiteral("createAnswer")) {
      if (session->peer == nullptr)
        continue;
      QString err;
      const QString sdp = type == QStringLiteral("createOffer")
                              ? session->peer->createOffer(&err)
                              : session->peer->createAnswer(&err);
      if (sdp.isEmpty()) {
        emit logMessage(QStringLiteral("通话 %1 失败:%2").arg(type, err));
        fallbackCallMedia(session, QStringLiteral("%1 失败").arg(type));
        continue;
      }
      reportCallSignal(
          type == QStringLiteral("createOffer")
              ? QStringLiteral("call.localOffer")
              : QStringLiteral("call.localAnswer"),
          generation, QJsonObject{{QStringLiteral("sdp"), sdp}});
    } else if (type == QStringLiteral("setRemoteDescription")) {
      if (session->peer == nullptr)
        continue;
      QString err;
      if (!session->peer->setRemoteDescription(
              action.value(QStringLiteral("sdp")).toString(),
              action.value(QStringLiteral("kind")).toString() ==
                  QStringLiteral("offer"),
              &err)) {
        emit logMessage(
            QStringLiteral("通话 setRemoteDescription 失败:%1").arg(err));
        fallbackCallMedia(session, QStringLiteral("远端 SDP 设置失败"));
      }
    } else if (type == QStringLiteral("addIceCandidate")) {
      if (session->peer != nullptr)
        session->peer->addIceCandidate(
            action.value(QStringLiteral("candidate")).toString(),
            action.value(QStringLiteral("sdpMid")).toString(),
            action.value(QStringLiteral("sdpMLineIndex")).toInt(-1));
    } else if (type == QStringLiteral("createDataChannel") ||
               type == QStringLiteral("closeDataChannel")) {
      qDebug() << "通话 DataChannel 动作忽略(通话不用 DC)";
    } else {
      qDebug() << "未知 callAction:" << type;
    }
  }
}

void WebRtcSessions::startCallPeer(qint64 generation,
                                   const QString &peerId) {
  if (generation < 0)
    return;
  if (call_ != nullptr && call_->generation == generation)
    return;
  stopCall(QStringLiteral("通话 PC 切换"));
  auto *session = new CallSession;
  session->generation = generation;
  session->peerId = peerId;
  call_ = session;

  LlRtcPeer::Config config;
  config.iceServers = fetchIceServers(QStringLiteral("通话"));
  config.sendVideoCodec = kSendVideoCodec;
  config.recvVideo = true;
  config.sendAudio = true;
  config.recvAudio = true;
  config.dataChannels = false;
  config.decodeVp8 = true;
  auto *peer = new LlRtcPeer(this);
  session->peer = peer;
  connect(peer, &LlRtcPeer::eventReceived, this,
          [this, session](const QJsonObject &event) {
            onCallEvent(session, event);
          });
  connect(peer, &LlRtcPeer::mediaReceived, this,
          [this, session](int kind, int codec, bool keyframe, int width,
                          int height, const QByteArray &data) {
            onCallMedia(session, kind, codec, keyframe, width, height,
                        data);
          });
  QString err;
  if (!peer->create(config, &err)) {
    fallbackCallMedia(session,
                      QStringLiteral("WebRTC 不可用:%1").arg(err));
    return;
  }
  setCallStatus(QStringLiteral("WebRTC 建连中…"));
  emit logMessage(QStringLiteral("通话 WebRTC 建连中(generation=%1)")
                      .arg(generation));
  session->watchdog = new QTimer(this);
  session->watchdog->setSingleShot(true);
  connect(session->watchdog, &QTimer::timeout, this, [this, session] {
    if (call_ == session && !session->connected &&
        !session->mediaFallback)
      fallbackCallMedia(session,
                        QStringLiteral("8 秒内未连通,媒体走帧通道"));
  });
  session->watchdog->start(kConnectTimeoutMs);
}

void WebRtcSessions::onCallEvent(CallSession *session,
                                 const QJsonObject &event) {
  if (call_ != session)
    return;
  const QString type = event.value(QStringLiteral("type")).toString();
  if (type == QStringLiteral("iceCandidate")) {
    const QString candidate =
        event.value(QStringLiteral("candidate")).toString();
    if (candidate.isEmpty())
      return;
    reportCallSignal(
        QStringLiteral("call.localCandidate"), session->generation,
        QJsonObject{
            {QStringLiteral("candidate"), candidate},
            {QStringLiteral("sdpMid"),
             event.value(QStringLiteral("sdpMid")).toString()},
            {QStringLiteral("sdpMLineIndex"),
             event.value(QStringLiteral("sdpMLineIndex")).toInt(0)},
        });
  } else if (type == QStringLiteral("iceComplete")) {
    reportCallSignal(QStringLiteral("call.localCandidate"),
                     session->generation,
                     QJsonObject{
                         {QStringLiteral("candidate"), QString()},
                         {QStringLiteral("sdpMid"), QString()},
                         {QStringLiteral("sdpMLineIndex"), 0},
                     });
  } else if (type == QStringLiteral("connectionState")) {
    const QString state = event.value(QStringLiteral("state")).toString();
    emit logMessage(QStringLiteral("通话 WebRTC 连接状态:%1").arg(state));
    reportCallSignal(
        QStringLiteral("call.iceState"), session->generation,
        QJsonObject{{QStringLiteral("state"),
                     state == QStringLiteral("connecting")
                         ? QStringLiteral("checking")
                         : state}});
    if (state == QStringLiteral("connected")) {
      if (!session->connected || session->mediaFallback) {
        session->connected = true;
        session->mediaFallback = false;
        if (session->watchdog != nullptr)
          session->watchdog->stop();
        if (callEncoder_ != nullptr)
          callEncoder_->requestKeyframe();
        setCallStatus(QStringLiteral("WebRTC 已连通 · 音视频传输中"));
      }
    } else if (state == QStringLiteral("failed")) {
      fallbackCallMedia(session, QStringLiteral("WebRTC 连接失败"));
    } else if (state == QStringLiteral("disconnected")) {
      QTimer::singleShot(kDisconnectGraceMs, this, [this, session] {
        if (call_ == session && session->connected) {
          session->connected = false;
          fallbackCallMedia(session, QStringLiteral("WebRTC 连接中断"));
        }
      });
    }
  } else if (type == QStringLiteral("track")) {
    emit logMessage(QStringLiteral("通话 WebRTC 收到远端轨道:%1/%2")
                        .arg(event.value(QStringLiteral("kind")).toString(),
                             event.value(QStringLiteral("codec")).toString()));
  } else if (type == QStringLiteral("error")) {
    emit logMessage(QStringLiteral("通话 WebRTC 提示:%1")
                        .arg(event.value(QStringLiteral("message"))
                                 .toString()));
  }
}

void WebRtcSessions::onCallMedia(CallSession *session, int kind, int codec,
                                 bool /*keyframe*/, int width, int height,
                                 const QByteArray &data) {
  if (call_ != session)
    return;
  if (kind == 1) { // PCM16
    emit callAudioReady(data);
    return;
  }
  if (kind == 2) { // I420
    const QImage image = i420ToImage(data, width, height);
    if (!image.isNull())
      emit callFrameReady(image);
    return;
  }
  if (kind != 0 || codec != 0)
    return; // VP8/VP9 等 I420
#ifdef _WIN32
  if (callDecoder_ == nullptr) {
    callDecoder_ = new MfH264Decoder;
    const QString error = callDecoder_->start(width > 0 ? width : 640,
                                              height > 0 ? height : 480);
    if (!error.isEmpty()) {
      emit logMessage(error + QStringLiteral(",通话视频回退 JPEG"));
      delete callDecoder_;
      callDecoder_ = nullptr;
      fallbackCallMedia(session, QStringLiteral("H264 硬解不可用"));
      return;
    }
  }
  QImage image;
  const QString error = callDecoder_->feed(data, &image);
  if (!error.isEmpty()) {
    emit logMessage(error + QStringLiteral(",通话视频回退 JPEG"));
    fallbackCallMedia(session, QStringLiteral("H264 硬解出错"));
    return;
  }
  if (!image.isNull())
    emit callFrameReady(image);
#else
  Q_UNUSED(width);
  Q_UNUSED(height);
  if (!session->mediaFallback) {
    // Linux 无 H264 解码器:媒体回退帧通道并如实标注。
    // 对端(Android)连通后停发 JPEG,视频可能无画面,
    // 音频仍走 WebRTC;此限制见报告。
    fallbackCallMedia(
        session,
        QStringLiteral("对方 H264 视频本机无解码器(Linux 未接)"));
  }
#endif
}

void WebRtcSessions::reportCallSignal(const QString &method,
                                      qint64 generation,
                                      QJsonObject fields) {
  fields.insert(QStringLiteral("generation"),
                static_cast<double>(generation));
  QString err;
  const QJsonObject outcome = engine_->call(method, fields, &err);
  if (!err.isEmpty()) {
    emit logMessage(
        QStringLiteral("通话信令 %1 未发出:%2").arg(method, err));
    return;
  }
  handleCallOutcome(outcome);
}

void WebRtcSessions::fallbackCallMedia(CallSession *session,
                                       const QString &reason) {
  if (call_ != session || session->mediaFallback)
    return;
  session->mediaFallback = true;
  session->connected = false;
  if (session->watchdog != nullptr)
    session->watchdog->stop();
  setCallStatus(QStringLiteral("WebRTC 未连通:%1 · 媒体走 JPEG/PCM 帧通道")
                    .arg(reason));
  emit logMessage(
      QStringLiteral("通话 WebRTC 媒体回退帧通道:%1").arg(reason));
  // PC 不关:迟到连通时 onCallEvent 切回。
}

void WebRtcSessions::stopCall(const QString &reason) {
  CallSession *session = call_;
  if (session == nullptr)
    return;
  call_ = nullptr;
  if (session->watchdog != nullptr)
    session->watchdog->deleteLater();
  if (session->peer != nullptr) {
    session->peer->close();
    session->peer->deleteLater();
  }
  if (callEncoder_ != nullptr) {
    callEncoder_->stop();
    delete callEncoder_;
    callEncoder_ = nullptr;
  }
#ifdef _WIN32
  if (callDecoder_ != nullptr) {
    callDecoder_->stop();
    delete callDecoder_;
    callDecoder_ = nullptr;
  }
#endif
  setCallStatus(QString());
  delete session;
  qDebug() << "通话 WebRTC 会话停止:" << reason;
}

bool WebRtcSessions::onCameraImage(const QImage &image) {
  CallSession *session = call_;
  if (session == nullptr || session->peer == nullptr || callCameraOff_)
    return false;
  if (!callWebRtcConnected())
    return false; // 连通前 JPEG 帧通道
  int width = 0, height = 0;
  const QByteArray i420 = imageToI420(image, &width, &height);
  if (i420.isEmpty())
    return false;
#ifdef _WIN32
  // Windows:MF H264(对齐 iOS 通话 H264 期望),不走 libvpx。
  if (callEncoder_ == nullptr) {
    callEncoder_ = new MfH264Encoder;
    const QString error = callEncoder_->start(width, height, 10, 0);
    if (!error.isEmpty()) {
      fallbackCallMedia(
          session,
          QStringLiteral("MF H264 编码不可用:%1").arg(error));
      return false;
    }
    emit logMessage(QStringLiteral("通话 H264 编码后端:%1")
                        .arg(callEncoder_->backendName()));
  }
  QByteArray annexB;
  bool keyframe = false;
  const QString encodeError = callEncoder_->encodeI420(
      i420, width, height, 100, &annexB, &keyframe);
  if (!encodeError.isEmpty()) {
    if (++session->encodeFailStreak >= 3)
      fallbackCallMedia(
          session,
          QStringLiteral("MF H264 编码连续失败:%1").arg(encodeError));
    return false;
  }
  session->encodeFailStreak = 0;
  if (annexB.isEmpty())
    return false; // 异步缓冲中,本帧走 JPEG 保底
  QString err;
  if (session->peer->sendVideo(0, annexB, 100, &err)) {
    session->sendFailStreak = 0;
    session->videoSent = true;
    return true;
  }
  if (++session->sendFailStreak > 50)
    fallbackCallMedia(
        session,
        QStringLiteral("H264 帧持续投递失败(协商 codec 可能不符):%1")
            .arg(err));
  return false;
#else
  QString err;
  if (!session->peer->sendVideoI420(i420, width, height, 100, &err)) {
    if (err.contains(QStringLiteral("rc=-4")))
      fallbackCallMedia(
          session,
          QStringLiteral("VP8 软编不可用(libvpx 缺失):%1").arg(err));
    return false;
  }
  session->videoSent = true;
  return true;
#endif
}

bool WebRtcSessions::sendCallAudio(const QByteArray &pcm16Le) {
  if (!callWebRtcConnected() || call_->peer == nullptr)
    return false;
  return call_->peer->sendAudioPcm16(pcm16Le);
}

// ---------------------------------------------------------------- I420

QByteArray imageToI420(const QImage &image, int *outWidth, int *outHeight) {
  if (image.isNull())
    return {};
  const QImage rgb = image.convertToFormat(QImage::Format_RGB888);
  const int width = rgb.width() & ~1;
  const int height = rgb.height() & ~1;
  if (width < 2 || height < 2)
    return {};
  if (outWidth != nullptr)
    *outWidth = width;
  if (outHeight != nullptr)
    *outHeight = height;
  QByteArray out(width * height * 3 / 2, Qt::Uninitialized);
  uint8_t *yPlane = reinterpret_cast<uint8_t *>(out.data());
  uint8_t *uPlane = yPlane + width * height;
  uint8_t *vPlane = uPlane + (width / 2) * (height / 2);
  for (int row = 0; row < height; ++row) {
    const uint8_t *src = rgb.constScanLine(row);
    uint8_t *yRow = yPlane + row * width;
    for (int col = 0; col < width; ++col) {
      const int r = src[col * 3 + 0];
      const int g = src[col * 3 + 1];
      const int b = src[col * 3 + 2];
      yRow[col] = static_cast<uint8_t>(
          qBound(0, ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16, 255));
    }
    if ((row & 1) == 0) {
      uint8_t *uRow = uPlane + (row / 2) * (width / 2);
      uint8_t *vRow = vPlane + (row / 2) * (width / 2);
      const uint8_t *srcNext = rgb.constScanLine(row + 1);
      for (int col = 0; col < width; col += 2) {
        // 2x2 平均后转 UV。
        const int r = (src[col * 3] + src[col * 3 + 3] + srcNext[col * 3] +
                       srcNext[col * 3 + 3]) /
                      4;
        const int g = (src[col * 3 + 1] + src[col * 3 + 4] +
                       srcNext[col * 3 + 1] + srcNext[col * 3 + 4]) /
                      4;
        const int b = (src[col * 3 + 2] + src[col * 3 + 5] +
                       srcNext[col * 3 + 2] + srcNext[col * 3 + 5]) /
                      4;
        uRow[col / 2] = static_cast<uint8_t>(qBound(
            0, ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128, 255));
        vRow[col / 2] = static_cast<uint8_t>(qBound(
            0, ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128, 255));
      }
    }
  }
  return out;
}

QImage i420ToImage(const QByteArray &data, int width, int height) {
  if (width <= 0 || height <= 0)
    return {};
  const int ySize = width * height;
  const int uvWidth = (width + 1) / 2;
  const int uvHeight = (height + 1) / 2;
  if (data.size() < ySize + 2 * uvWidth * uvHeight)
    return {};
  const uint8_t *yPlane =
      reinterpret_cast<const uint8_t *>(data.constData());
  const uint8_t *uPlane = yPlane + ySize;
  const uint8_t *vPlane = uPlane + uvWidth * uvHeight;
  QImage image(width, height, QImage::Format_RGB888);
  for (int row = 0; row < height; ++row) {
    uint8_t *out = image.scanLine(row);
    const uint8_t *yRow = yPlane + row * width;
    const uint8_t *uRow = uPlane + (row / 2) * uvWidth;
    const uint8_t *vRow = vPlane + (row / 2) * uvWidth;
    for (int col = 0; col < width; ++col) {
      const int y = (yRow[col] - 16) * 298;
      const int u = uRow[col / 2] - 128;
      const int v = vRow[col / 2] - 128;
      out[col * 3 + 0] = static_cast<uint8_t>(
          qBound(0, (y + 409 * v + 128) >> 8, 255));
      out[col * 3 + 1] = static_cast<uint8_t>(
          qBound(0, (y - 100 * u - 208 * v + 128) >> 8, 255));
      out[col * 3 + 2] = static_cast<uint8_t>(
          qBound(0, (y + 516 * u + 128) >> 8, 255));
    }
  }
  return image;
}
