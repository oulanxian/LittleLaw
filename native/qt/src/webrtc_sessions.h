#pragma once
// WebRTC 会话总控(Qt 壳,3.1.0):远控 + 通话两条
// PeerConnection 的建连、信令搬运与媒体接线。
//
// 媒体策略:
// - 远控画面只走 WebRTC,JPEG 回退已删除(从未生效):
//   被控截屏 QImage 转 I420,Windows MF H264 编码
//   (硬件 MFT 优先/CMS 软件兜底,与 iOS 主控 H264
//   期望对齐,不依赖未打包的 libvpx.dll),Linux
//   libvpx VP8 软编(系统库)。编码/协商/解码失败
//   明确诊断上屏并关 PC,不再回退 JPEG 假装有画面。
// - 远控主控:offer -> answer;VP8 经 decodeVp8 转 I420
//   显示,H264 走 MF 硬解(Windows);Linux 无 H264
//   解码器时明确失败报错。
// - 通话:摄像头 I420(Windows MF H264/Linux VP8)+
//   麦 PCM16 走 WebRTC;连通前音视频走
//   call.sendMediaFrame(JPEG/PCM),连通后切换
//   (通话 JPEG 帧通道保留,与远控无关)。
// - 8 秒未连通:远控关 PC + webrtcBye + 失败诊断;
//   通话媒体回退帧通道,PC 保留待迟到连通切回。
// - 输入:主控优先 DataChannel(ll-input/ll-pointer),
//   失败回退 remote.sendInput 信令;被控收到经
//   inputReceived 交 MainWindow 过权限后注入
//   (Windows SendInput / Linux X11 XTest,Wayland
//   如实报错)。
//
// 信令:远控 remote.webrtcOffer/Answer/Ice/IceComplete/
// Bye + remoteWebRtc* 事件;通话 callActions 驱动 +
// call.localOffer/localAnswer/localCandidate/iceState。
// ICE 服务器取 facade webrtc.iceServers,取不到空数组
// 并如实日志。
#include <QImage>
#include <QJsonArray>
#include <QJsonObject>
#include <QObject>
#include <QString>
#include <QVector>

class Engine;
class LlRtcPeer;
class MfH264Encoder;
class QTimer;
#ifdef _WIN32
class MfH264Decoder;
#endif

class WebRtcSessions : public QObject {
  Q_OBJECT
public:
  explicit WebRtcSessions(Engine *engine, QObject *parent = nullptr);
  ~WebRtcSessions() override;

  QString remoteStatus() const { return remoteStatus_; }
  QString callStatus() const { return callStatus_; }
  bool remoteWebRtcActive() const;
  bool callWebRtcConnected() const;

  // 随 remote.state 同步启停远控 PC(syncCallRemoteState)。
  void syncRemote(const QString &state, const QString &role,
                  const QString &peerId, bool publicHostActive);
  // remoteWebRtc* 事件入口(pollEvents 分发)。
  void handleRemoteSignal(const QJsonObject &event);
  void stopRemote(const QString &reason);
  // 被控截屏帧(ScreenCapture 每帧调用);
  // true=本帧已真投递 WebRTC 轨(供状态计数,不假成功)。
  bool onCaptureImage(const QImage &image, int durationMs);
  // 主控输入优先 DataChannel;true=已走 DC。
  bool sendRemoteInput(const QJsonObject &event);

  // 随 call.state 同步(idle 全停)。
  void syncCall(const QString &state, bool cameraOff);
  void handleCallActions(const QJsonArray &actions);
  void handleCallOutcome(const QJsonObject &outcome);
  void stopCall(const QString &reason);
  // 摄像头帧(CallMedia 每帧调用);true=WebRTC 已消费。
  bool onCameraImage(const QImage &image);
  // 麦克风 PCM;true=已走 WebRTC。
  bool sendCallAudio(const QByteArray &pcm16Le);

signals:
  void logMessage(const QString &text);
  void statusChanged();
  void remoteFrameReady(const QImage &image);
  void callFrameReady(const QImage &image);
  void callAudioReady(const QByteArray &pcm16Le);
  // DataChannel 输入事件(MainWindow 过权限后注入)。
  void inputReceived(const QJsonObject &event);

private:
  struct RemoteSession;
  struct CallSession;

  QJsonArray fetchIceServers(const QString &scene);
  void startRemotePeer(RemoteSession *session);
  void onRemoteEvent(RemoteSession *session, const QJsonObject &event);
  void onRemoteMedia(RemoteSession *session, int kind, int codec,
                     bool keyframe, int width, int height,
                     const QByteArray &data);
  void failRemote(RemoteSession *session, const QString &reason,
                      bool sendBye = true);
  void sendRemoteSignal(RemoteSession *session, const QString &method,
                        const QJsonObject &fields, int attempt = 0);
  void setRemoteStatus(const QString &text);

  void startCallPeer(qint64 generation, const QString &peerId);
  void onCallEvent(CallSession *session, const QJsonObject &event);
  void onCallMedia(CallSession *session, int kind, int codec,
                   bool keyframe, int width, int height,
                   const QByteArray &data);
  void fallbackCallMedia(CallSession *session, const QString &reason);
  void reportCallSignal(const QString &method, qint64 generation,
                        QJsonObject fields);
  void setCallStatus(const QString &text);

  Engine *engine_;
  RemoteSession *remote_ = nullptr;
  CallSession *call_ = nullptr;
  QVector<QJsonObject> pendingRemoteSignals_;
  QString remoteStatus_;
  QString callStatus_;
  bool callCameraOff_ = false;
  MfH264Encoder *remoteEncoder_ = nullptr;
  MfH264Encoder *callEncoder_ = nullptr;
#ifdef _WIN32
  MfH264Decoder *remoteDecoder_ = nullptr;
  MfH264Decoder *callDecoder_ = nullptr;
#endif
};

// QImage -> I420 紧凑平面(BT.601 limited,偶数尺寸裁剪)。
// 返回空=转换失败;outWidth/outHeight 回填实际尺寸。
QByteArray imageToI420(const QImage &image, int *outWidth, int *outHeight);
// I420 紧凑平面 -> QImage(BT.601 limited)。
QImage i420ToImage(const QByteArray &data, int width, int height);

// 被控输入注入(Windows SendInput / Linux X11 XTest)。
// event 形状与 UI 一致:pointerDown/Up/Move、wheel、
// keyDown/Up、textInput、clipboard(剪贴板由调用方处理,
// 本函数返回错误说明)。失败返回详细原因,成功空串。
QString injectRemoteInputEvent(const QJsonObject &event);
