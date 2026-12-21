#pragma once
// llwebrtc PeerConnection 的 Qt 封装(3.1.0)。
//
// 一实例一 PeerConnection:远控与通话各建各的。信令不走
// 这里——offer/answer/ICE 由 WebRtcSessions 经 llcore
// facade(remote.webrtcOffer 等 / call.localOffer 等)搬运。
//
// 回调在 llwebrtc 每 peer 专用线程触发,本类拷贝数据后
// 以 QueuedConnection 派发到本对象所在线程(主线程),
// 信号处理里可安全碰 UI/Engine。
//
// 可用性:CMake 未链接到 libllwebrtc(LL_HAVE_LLWEBRTC
// 未定义)时 available()=false,create() 返回详细原因,
// 调用方如实回退 JPEG,不假装 WebRTC 可用。
#include <QByteArray>
#include <QJsonArray>
#include <QJsonObject>
#include <QObject>
#include <QString>

#include <cstddef>
#include <cstdint>

struct llrtc_peer;

class LlRtcPeer : public QObject {
  Q_OBJECT
public:
  explicit LlRtcPeer(QObject *parent = nullptr);
  ~LlRtcPeer() override;

  static bool available();
  static QString unavailableReason();

  // config 字段与 llrtc config_json 契约对应:
  // iceServers 数组原样透传;sendVideoCodec
  // "h264|vp8|vp9|none"。
  struct Config {
    QJsonArray iceServers;
    QString sendVideoCodec = QStringLiteral("none");
    bool recvVideo = false;
    bool sendAudio = false;
    bool recvAudio = false;
    bool dataChannels = false;
    bool decodeVp8 = false;
  };

  bool create(const Config &config, QString *error);
  bool isCreated() const { return peer_ != nullptr; }
  QString createOffer(QString *error);
  QString createAnswer(QString *error);
  bool setRemoteDescription(const QString &sdp, bool isOffer,
                            QString *error);
  // 单个 candidate 失败不致命,只记日志返回 false。
  bool addIceCandidate(const QString &candidate, const QString &sdpMid,
                       int sdpMLineIndex);
  // codec 0=h264/1=vp8/2=vp9;协商未完成返回 false。
  bool sendVideo(int codec, const QByteArray &data, int durationMs,
                 QString *error = nullptr);
  // I420 原始帧 -> libvpx VP8/VP9 软编上轨;libvpx 缺失
  // 返回 false 且 error 带 llrtc_last_error 原文。
  bool sendVideoI420(const QByteArray &data, int width, int height,
                     int durationMs, QString *error = nullptr);
  bool sendAudioPcm16(const QByteArray &pcm16Le);
  // DataChannel(ll-input 可靠有序/ll-pointer 无序);
  // 通道尚不存在返回 false,调用方回退信令通道。
  bool sendData(const QString &label, const QByteArray &data);
  void close();

signals:
  // event JSON 已解析(iceCandidate/iceComplete/
  // connectionState/dataChannel/track/error)。
  void eventReceived(const QJsonObject &event);
  // kind 0=编码样本(codec 0=h264/1=vp8/2=vp9),
  // 1=音频 PCM16 16k,2=I420 原始帧。
  void mediaReceived(int kind, int codec, bool keyframe, int width,
                     int height, const QByteArray &data);

private:
  llrtc_peer *peer_ = nullptr;
  bool closed_ = false;
  friend void llrtcEventTrampoline(void *, const char *);
  friend void llrtcMediaTrampoline(void *, int, int, int, int, int,
                                   int64_t, const uint8_t *, size_t);
};
