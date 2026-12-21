#include "webrtc_sessions.h"

#include <QDateTime>
#include <QJsonDocument>
#include <QDebug>
#include <QTimer>

#include <cstdint>

#include "engine.h"
#include "llrtc_peer.h"
#ifdef _WIN32
#include "mf_h264.h"
#endif

namespace {
constexpr int kConnectTimeoutMs = 8000;
constexpr int kDisconnectGraceMs = 3000;
const QString kInputLabel = QStringLiteral("ll-input");
const QString kPointerLabel = QStringLiteral("ll-pointer");
} // namespace

struct WebRtcSessions::RemoteSession {
  QString peerId;
  QString role; // host / controller
  LlRtcPeer *peer = nullptr;
  bool connected = false;
  bool gotVideo = false;
  bool fallback = false;
  bool jpegResumeRequested = false;
  bool i420UnsupportedLogged = false;
  QTimer *watchdog = nullptr;
  QTimer *disconnectGrace = nullptr;
};

struct WebRtcSessions::CallSession {
  qint64 generation = -1;
  QString peerId;
  LlRtcPeer *peer = nullptr;
  bool connected = false;
  bool mediaFallback = false;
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
  return remote_ != nullptr && remote_->connected && !remote_->fallback;
}

bool WebRtcSessions::callWebRtcConnected() const {
  return call_ != nullptr && call_->connected && !call_->mediaFallback;
}

bool WebRtcSessions::shouldSendRemoteJpeg() const {
  if (remote_ == nullptr || remote_->role != QStringLiteral("host"))
    return true;
  return !remote_->connected || remote_->fallback ||
         remote_->jpegResumeRequested;
}

bool WebRtcSessions::shouldPollRemoteJpeg() const {
  if (remote_ == nullptr ||
      remote_->role != QStringLiteral("controller"))
    return true;
  return remote_->fallback ||
         !(remote_->connected && remote_->gotVideo);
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
          "公网临时协助走 JPEG 帧通道(WebRTC 信令需配对会话)"));
    } else if (!publicHostActive &&
               remoteStatus_.startsWith(QStringLiteral("公网"))) {
      setRemoteStatus(QString());
    }
    stopRemote(QStringLiteral("会话结束"));
    return;
  }
  if (remote_ != nullptr && remote_->peerId == peerId &&
      remote_->role == role)
    return; // 已在尝试/已连通/已回退,本会话内不重试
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
    // 被控 VP8 软编(I420 上行);libvpx 缺失时 send 报错
    // 回退 JPEG 并在 UI/日志标注。
    config.sendVideoCodec = QStringLiteral("vp8");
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
    fallbackRemote(session, QStringLiteral("WebRTC 不可用:%1").arg(err));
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
    if (remote_ == session && !session->connected && !session->fallback)
      fallbackRemote(session,
                     QStringLiteral("8 秒内未连通(ICE 候选不通或对端未响应)"));
  });
  session->watchdog->start(kConnectTimeoutMs);

  if (session->role == QStringLiteral("host")) {
    QString offerErr;
    const QString offer = peer->createOffer(&offerErr);
    if (offer.isEmpty()) {
      fallbackRemote(session,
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
  if (remote_ != session || session->fallback)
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
                ? QStringLiteral("WebRTC 已连通 · VP8 软编传输中")
                : QStringLiteral("WebRTC 已连通 · 等待首帧画面…"));
        if (session->role == QStringLiteral("controller")) {
          QTimer::singleShot(kConnectTimeoutMs, this, [this, session] {
            if (remote_ == session && session->connected &&
                !session->gotVideo && !session->fallback)
              fallbackRemote(session,
                             QStringLiteral("WebRTC 已连通但 8 秒无画面帧"));
          });
        }
      }
    } else if (state == QStringLiteral("disconnected")) {
      if (session->connected && !session->fallback) {
        if (session->disconnectGrace == nullptr) {
          session->disconnectGrace = new QTimer(this);
          session->disconnectGrace->setSingleShot(true);
          connect(session->disconnectGrace, &QTimer::timeout, this,
                  [this, session] {
                    if (remote_ == session && !session->fallback)
                      fallbackRemote(
                          session,
                          QStringLiteral("WebRTC 连接中断(disconnected)"));
                  });
        }
        session->disconnectGrace->start(kDisconnectGraceMs);
      }
    } else if (state == QStringLiteral("failed") ||
               state == QStringLiteral("closed")) {
      if (!session->fallback)
        fallbackRemote(session,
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
      session->jpegResumeRequested = true;
      setRemoteStatus(
          QStringLiteral("对方要求回退 JPEG 画面(WebRTC 输入通道保留)"));
      emit logMessage(
          QStringLiteral("主控要求回退 JPEG 画面,已恢复 JPEG 上行"));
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
  if (remote_ != session || session->fallback)
    return;
  if (kind == 2) { // I420(VP8/VP9 软解)
    const QImage image = i420ToImage(data, width, height);
    if (image.isNull())
      return;
    if (!session->gotVideo) {
      session->gotVideo = true;
      setRemoteStatus(QStringLiteral("WebRTC 已连通 · 画面传输中"));
      emit logMessage(QStringLiteral("远控 WebRTC 首帧到达,停 JPEG 拉帧"));
    }
    emit remoteFrameReady(image);
    return;
  }
  if (kind != 0)
    return;
  if (codec != 0) {
    // VP8/VP9 样本后紧随 I420(decodeVp8),样本丢弃;
    // libvpx 缺失无 I420 时 8 秒无画面看门狗回退。
    return;
  }
  // H264 编码样本:Windows MF 硬解;Linux 无解码器,
  // 发 fallbackRequest 让被控恢复 JPEG,本地回退拉帧
  // (PC 保留,输入仍走 DataChannel)。
#ifdef _WIN32
  if (remoteDecoder_ == nullptr) {
    remoteDecoder_ = new MfH264Decoder;
    const QString error = remoteDecoder_->start(
        width > 0 ? width : 1280, height > 0 ? height : 720);
    if (!error.isEmpty()) {
      emit logMessage(error + QStringLiteral(",远控画面回退 JPEG"));
      delete remoteDecoder_;
      remoteDecoder_ = nullptr;
      session->peer->sendData(
          kInputLabel,
          QByteArrayLiteral("{\"kind\":\"fallbackRequest\"}"));
      session->fallback = true;
      setRemoteStatus(QStringLiteral(
          "H264 硬解不可用,已回退 JPEG 画面(WebRTC 输入保留)"));
      return;
    }
  }
  QImage image;
  const QString error = remoteDecoder_->feed(data, &image);
  if (!error.isEmpty()) {
    emit logMessage(error + QStringLiteral(",远控画面回退 JPEG"));
    session->peer->sendData(
        kInputLabel, QByteArrayLiteral("{\"kind\":\"fallbackRequest\"}"));
    session->fallback = true;
    setRemoteStatus(QStringLiteral(
        "H264 硬解出错,已回退 JPEG 画面(WebRTC 输入保留)"));
    return;
  }
  if (!image.isNull()) {
    if (!session->gotVideo) {
      session->gotVideo = true;
      setRemoteStatus(QStringLiteral("WebRTC 已连通 · H264 硬解画面中"));
      emit logMessage(QStringLiteral("远控 WebRTC 首帧到达,停 JPEG 拉帧"));
    }
    emit remoteFrameReady(image);
  }
#else
  Q_UNUSED(width);
  Q_UNUSED(height);
  if (!session->fallback) {
    session->fallback = true;
    const bool sent = session->peer->sendData(
        kInputLabel, QByteArrayLiteral("{\"kind\":\"fallbackRequest\"}"));
    setRemoteStatus(QStringLiteral(
        "对方 H264 画面本机无解码器(Linux 未接),已回退 JPEG"
        "画面(WebRTC 输入保留)"));
    emit logMessage(QStringLiteral(
        "收到 H264 画面但 Linux 无解码器,已%1被控恢复 JPEG 上行")
                        .arg(sent ? QStringLiteral("通知")
                                  : QStringLiteral("尝试通知(通道未开)")));
  }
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
  if (session->fallback)
    return;
  LlRtcPeer *peer = session->peer;
  QString err;
  if (type == QStringLiteral("remoteWebRtcOffer")) {
    if (session->role != QStringLiteral("controller"))
      return;
    if (!peer->setRemoteDescription(
            event.value(QStringLiteral("sdp")).toString(), true, &err)) {
      fallbackRemote(session,
                     QStringLiteral("setRemoteDescription(offer) 失败:%1")
                         .arg(err));
      return;
    }
    const QString answer = peer->createAnswer(&err);
    if (answer.isEmpty()) {
      fallbackRemote(session,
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
      fallbackRemote(session,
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
    fallbackRemote(session,
                   QStringLiteral("对方已关闭 WebRTC%1")
                       .arg(reason.isEmpty()
                                ? QString()
                                : QStringLiteral(":") + reason),
                   /*sendBye=*/false);
  }
}

void WebRtcSessions::fallbackRemote(RemoteSession *session,
                                    const QString &reason, bool sendBye) {
  if (remote_ != session || session->fallback)
    return;
  session->fallback = true;
  session->connected = false;
  if (session->watchdog != nullptr)
    session->watchdog->stop();
  if (session->disconnectGrace != nullptr)
    session->disconnectGrace->stop();
#ifdef _WIN32
  if (remoteDecoder_ != nullptr) {
    remoteDecoder_->stop();
    delete remoteDecoder_;
    remoteDecoder_ = nullptr;
  }
#endif
  setRemoteStatus(QStringLiteral("WebRTC 未连通:%1 · 已回退 JPEG 帧通道")
                      .arg(reason));
  emit logMessage(QStringLiteral("远控 WebRTC 回退 JPEG:%1").arg(reason));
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

void WebRtcSessions::onCaptureImage(const QImage &image, int durationMs) {
  RemoteSession *session = remote_;
  if (session == nullptr || session->role != QStringLiteral("host") ||
      session->fallback || session->jpegResumeRequested ||
      session->peer == nullptr)
    return;
  int width = 0, height = 0;
  const QByteArray i420 = imageToI420(image, &width, &height);
  if (i420.isEmpty())
    return;
  QString err;
  if (!session->peer->sendVideoI420(i420, width, height, durationMs,
                                    &err)) {
    // 协商未完成(STATE)是建连期正常丢帧;UNSUPPORTED
    // (libvpx 缺失/codec 不符)是真不可用,回退并标注。
    if (err.contains(QStringLiteral("rc=-4")) &&
        !session->i420UnsupportedLogged) {
      session->i420UnsupportedLogged = true;
      fallbackRemote(session,
                     QStringLiteral("VP8 软编不可用(libvpx 缺失):%1")
                         .arg(err));
    }
  }
}

bool WebRtcSessions::sendRemoteInput(const QJsonObject &event) {
  RemoteSession *session = remote_;
  // 解码回退(session->fallback 但 PC 未关)时输入仍走 DC;
  // 真回退 fallbackRemote 已关 PC(peer=null)自然落回信令。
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
  config.sendVideoCodec = QStringLiteral("vp8");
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
  QString err;
  if (!session->peer->sendVideoI420(i420, width, height, 100, &err)) {
    if (err.contains(QStringLiteral("rc=-4")))
      fallbackCallMedia(
          session,
          QStringLiteral("VP8 软编不可用(libvpx 缺失):%1").arg(err));
    return false;
  }
  return true;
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
