#include "llrtc_peer.h"

#include <QDebug>
#include <QJsonArray>
#include <QJsonDocument>
#include <QPointer>

#if defined(LL_HAVE_LLWEBRTC)
#if __has_include("llrtc.h")
#include "llrtc.h"
#else
#include "llrtc_abi.h"
#endif
#endif

namespace {

#if defined(LL_HAVE_LLWEBRTC)
QString lastErrorText(const char *context, int rc) {
  const char *detail = llrtc_last_error();
  QString text = QStringLiteral("%1 失败:rc=%2")
                     .arg(QString::fromUtf8(context))
                     .arg(rc);
  if (detail != nullptr && detail[0] != '\0')
    text += QStringLiteral(":") + QString::fromUtf8(detail);
  return text;
}
#endif

} // namespace

// llwebrtc 回调线程 -> 主线程 QueuedConnection 派发。
// 数据在回调内拷贝;QPointer 防对象已销毁后投递。
void llrtcEventTrampoline(void *userdata, const char *eventJson) {
#if defined(LL_HAVE_LLWEBRTC)
  auto *self = static_cast<LlRtcPeer *>(userdata);
  if (self == nullptr || eventJson == nullptr)
    return;
  const QJsonObject event =
      QJsonDocument::fromJson(QByteArray(eventJson)).object();
  QPointer<LlRtcPeer> guard(self);
  QMetaObject::invokeMethod(
      self,
      [guard, event] {
        if (guard)
          emit guard->eventReceived(event);
      },
      Qt::QueuedConnection);
#else
  Q_UNUSED(userdata);
  Q_UNUSED(eventJson);
#endif
}

void llrtcMediaTrampoline(void *userdata, int kind, int codec, int keyframe,
                          int width, int height, int64_t /*timestampMs*/,
                          const uint8_t *data, size_t len) {
#if defined(LL_HAVE_LLWEBRTC)
  auto *self = static_cast<LlRtcPeer *>(userdata);
  if (self == nullptr || data == nullptr || len == 0)
    return;
  const QByteArray bytes(reinterpret_cast<const char *>(data),
                         static_cast<qsizetype>(len));
  QPointer<LlRtcPeer> guard(self);
  QMetaObject::invokeMethod(
      self,
      [guard, kind, codec, keyframe, width, height, bytes] {
        if (guard)
          emit guard->mediaReceived(kind, codec, keyframe != 0, width,
                                    height, bytes);
      },
      Qt::QueuedConnection);
#else
  Q_UNUSED(userdata);
  Q_UNUSED(kind);
  Q_UNUSED(codec);
  Q_UNUSED(keyframe);
  Q_UNUSED(width);
  Q_UNUSED(height);
  Q_UNUSED(data);
  Q_UNUSED(len);
#endif
}

LlRtcPeer::LlRtcPeer(QObject *parent) : QObject(parent) {}

LlRtcPeer::~LlRtcPeer() { close(); }

bool LlRtcPeer::available() {
#if defined(LL_HAVE_LLWEBRTC)
  return true;
#else
  return false;
#endif
}

QString LlRtcPeer::unavailableReason() {
#if defined(LL_HAVE_LLWEBRTC)
  return {};
#else
  return QStringLiteral(
      "libllwebrtc 未随包构建(CMake 未找到且 cargo build "
      "-p llwebrtc 兜底未产出),WebRTC 不可用");
#endif
}

bool LlRtcPeer::create(const Config &config, QString *error) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ != nullptr) {
    if (error)
      *error = QStringLiteral("LlRtcPeer 已创建,不能重复 create");
    return false;
  }
  const QJsonObject json{
      {QStringLiteral("iceServers"), config.iceServers},
      {QStringLiteral("sendVideoCodec"), config.sendVideoCodec},
      {QStringLiteral("recvVideo"), config.recvVideo},
      {QStringLiteral("sendAudio"), config.sendAudio},
      {QStringLiteral("recvAudio"), config.recvAudio},
      {QStringLiteral("dataChannels"), config.dataChannels},
      {QStringLiteral("decodeVp8"), config.decodeVp8},
  };
  const QByteArray configJson =
      QJsonDocument(json).toJson(QJsonDocument::Compact);
  llrtc_peer_t *peer = nullptr;
  const int rc = llrtc_peer_create(configJson.constData(),
                                   &llrtcEventTrampoline,
                                   &llrtcMediaTrampoline, this, &peer);
  if (rc != 0 || peer == nullptr) {
    if (error)
      *error = lastErrorText("llrtc_peer_create", rc);
    return false;
  }
  peer_ = peer;
  closed_ = false;
  return true;
#else
  Q_UNUSED(config);
  if (error)
    *error = unavailableReason();
  return false;
#endif
}

QString LlRtcPeer::createOffer(QString *error) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ == nullptr || closed_) {
    if (error)
      *error = QStringLiteral("LlRtcPeer 未创建或已关闭,不能 createOffer");
    return {};
  }
  char *sdp = nullptr;
  const int rc = llrtc_peer_create_offer(peer_, &sdp);
  if (rc != 0 || sdp == nullptr) {
    if (error)
      *error = lastErrorText("llrtc_peer_create_offer", rc);
    if (sdp != nullptr)
      llrtc_string_free(sdp);
    return {};
  }
  const QString out = QString::fromUtf8(sdp);
  llrtc_string_free(sdp);
  return out;
#else
  if (error)
    *error = unavailableReason();
  return {};
#endif
}

QString LlRtcPeer::createAnswer(QString *error) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ == nullptr || closed_) {
    if (error)
      *error = QStringLiteral("LlRtcPeer 未创建或已关闭,不能 createAnswer");
    return {};
  }
  char *sdp = nullptr;
  const int rc = llrtc_peer_create_answer(peer_, &sdp);
  if (rc != 0 || sdp == nullptr) {
    if (error)
      *error = lastErrorText("llrtc_peer_create_answer", rc);
    if (sdp != nullptr)
      llrtc_string_free(sdp);
    return {};
  }
  const QString out = QString::fromUtf8(sdp);
  llrtc_string_free(sdp);
  return out;
#else
  if (error)
    *error = unavailableReason();
  return {};
#endif
}

bool LlRtcPeer::setRemoteDescription(const QString &sdp, bool isOffer,
                                     QString *error) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ == nullptr || closed_) {
    if (error)
      *error = QStringLiteral("LlRtcPeer 未创建或已关闭");
    return false;
  }
  const QByteArray utf8 = sdp.toUtf8();
  const int rc =
      llrtc_peer_set_remote_description(peer_, utf8.constData(),
                                        isOffer ? 1 : 0);
  if (rc != 0) {
    if (error)
      *error = lastErrorText("llrtc_peer_set_remote_description", rc);
    return false;
  }
  return true;
#else
  Q_UNUSED(sdp);
  Q_UNUSED(isOffer);
  if (error)
    *error = unavailableReason();
  return false;
#endif
}

bool LlRtcPeer::addIceCandidate(const QString &candidate,
                                const QString &sdpMid, int sdpMLineIndex) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ == nullptr || closed_)
    return false;
  const QByteArray cand = candidate.toUtf8();
  const QByteArray mid = sdpMid.toUtf8();
  const int rc = llrtc_peer_add_ice_candidate(
      peer_, cand.constData(), mid.isEmpty() ? nullptr : mid.constData(),
      sdpMLineIndex);
  if (rc != 0) {
    qWarning() << "llrtc addIceCandidate 失败:"
               << lastErrorText("llrtc_peer_add_ice_candidate", rc);
    return false;
  }
  return true;
#else
  Q_UNUSED(candidate);
  Q_UNUSED(sdpMid);
  Q_UNUSED(sdpMLineIndex);
  return false;
#endif
}

bool LlRtcPeer::sendVideo(int codec, const QByteArray &data,
                          int durationMs, QString *error) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ == nullptr || closed_ || data.isEmpty())
    return false;
  const int rc = llrtc_peer_send_video(
      peer_, codec,
      reinterpret_cast<const uint8_t *>(data.constData()),
      static_cast<size_t>(data.size()),
      static_cast<uint32_t>(qMax(0, durationMs)));
  if (rc != 0) {
    if (error)
      *error = lastErrorText("llrtc_peer_send_video", rc);
    return false;
  }
  return true;
#else
  Q_UNUSED(codec);
  Q_UNUSED(data);
  Q_UNUSED(durationMs);
  if (error)
    *error = unavailableReason();
  return false;
#endif
}

bool LlRtcPeer::sendVideoI420(const QByteArray &data, int width, int height,
                              int durationMs, QString *error) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ == nullptr || closed_ || data.isEmpty())
    return false;
  const int rc = llrtc_peer_send_video_i420(
      peer_, reinterpret_cast<const uint8_t *>(data.constData()),
      static_cast<size_t>(data.size()), width, height,
      static_cast<uint32_t>(qMax(0, durationMs)));
  if (rc != 0) {
    if (error)
      *error = lastErrorText("llrtc_peer_send_video_i420", rc);
    return false;
  }
  return true;
#else
  Q_UNUSED(data);
  Q_UNUSED(width);
  Q_UNUSED(height);
  Q_UNUSED(durationMs);
  if (error)
    *error = unavailableReason();
  return false;
#endif
}

bool LlRtcPeer::sendAudioPcm16(const QByteArray &pcm16Le) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ == nullptr || closed_ || pcm16Le.size() < 2)
    return false;
  const int rc = llrtc_peer_send_audio_pcm16(
      peer_, reinterpret_cast<const int16_t *>(pcm16Le.constData()),
      static_cast<size_t>(pcm16Le.size() / 2), 16000);
  return rc == 0;
#else
  Q_UNUSED(pcm16Le);
  return false;
#endif
}

bool LlRtcPeer::sendData(const QString &label, const QByteArray &data) {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ == nullptr || closed_ || data.isEmpty())
    return false;
  const QByteArray labelUtf8 = label.toUtf8();
  const int rc = llrtc_peer_send_data(
      peer_, labelUtf8.constData(),
      reinterpret_cast<const uint8_t *>(data.constData()),
      static_cast<size_t>(data.size()));
  return rc == 0;
#else
  Q_UNUSED(label);
  Q_UNUSED(data);
  return false;
#endif
}

void LlRtcPeer::close() {
#if defined(LL_HAVE_LLWEBRTC)
  if (peer_ != nullptr) {
    // free 隐含 close 并等待回调线程排空;不在回调里调用
    // (本类回调已切主线程,析构/会话停止都在主线程)。
    llrtc_peer_free(peer_);
    peer_ = nullptr;
  }
#endif
  closed_ = true;
}
