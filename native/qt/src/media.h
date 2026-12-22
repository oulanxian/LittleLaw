#pragma once
// 真实媒体采集(Qt 壳):
// - ScreenCapture:QScreen::grabWindow 截屏 -> 降采样 ->
//   WebRTC I420(Windows MF H264/Linux VP8,
//   WebRtcSessions);远控画面只走 WebRTC,JPEG 回退
//   已删除,失败状态如实显示诊断。Wayland 下
//   grabWindow 可能返回空图,如实报错进 status。
// - CallMedia:Qt Multimedia 可用时 QAudioSource 采 PCM16
//   16k 单声道、QCamera+QVideoSink 取帧;WebRTC 连通前
//   走 call.sendMediaFrame(pcm16/jpeg),连通后走 PC
//   (PCM/H264|VP8)。QAudioSink 播放对端音频。构建未带
//   Multimedia 时同 API 桩,status 如实标注不可用。
#include <QImage>
#include <QObject>
#include <QString>
#include <QTimer>

#include <functional>

class Engine;
class WebRtcSessions;

class ScreenCapture : public QObject {
  Q_OBJECT
public:
  explicit ScreenCapture(Engine *engine, QObject *parent = nullptr);
  // WebRTC 会话总控:截屏帧喂 I420 编码上行。
  void setWebRtc(WebRtcSessions *webrtc) { webrtc_ = webrtc; }
  void setConfig(int maxWidth, int maxHeight, int fps);
  void setDisplayIndex(int index) { displayIndex_ = index < 0 ? 0 : index; }
  int displayIndex() const { return displayIndex_; }
  void start();
  void stop();
  bool isCapturing() const { return timer_.isActive(); }
  QString status() const { return status_; }
  // sent=WebRTC 真投递帧数,failed=截屏失败帧数;
  // 协助页与被控窗据此显示诊断,
  // 不再只报「共享中」掩盖未投递。
  qint64 sentFrames() const { return sent_; }
  qint64 failedFrames() const { return failed_; }
  QString lastError() const { return lastError_; }

private:
  void grabOnce();
  void noteFailure(const QString &reason);
  Engine *engine_;
  WebRtcSessions *webrtc_ = nullptr;
  QTimer timer_;
  int maxWidth_ = 1920;
  int maxHeight_ = 1080;
  int displayIndex_ = 0;
  qint64 sent_ = 0;
  qint64 failed_ = 0;
  qint64 consecutiveFailures_ = 0;
  int blackStreak_ = 0; // 连续全黑帧(锁屏/UAC 安全桌面等)
  QString status_;
  QString lastError_;
};

class CallMedia : public QObject {
  Q_OBJECT
public:
  explicit CallMedia(Engine *engine, QObject *parent = nullptr);
  // WebRTC 会话总控:麦/摄像头连通后走 PC,连通前帧通道。
  void setWebRtc(WebRtcSessions *webrtc) { webrtc_ = webrtc; }
  ~CallMedia() override;

  // 随 call.state 同步:connecting/active 采集,idle 全停。
  void sync(const QString &state, bool video, bool muted,
            bool cameraOff);
  void stopAll();
  bool isRunning() const { return running_; }
  QString status() const { return status_; }
  // 对端视频帧回调(主线程,通话窗显示)。
  std::function<void(const QImage &)> onRemoteVideo;
  // callMediaFrame 事件分发(音频播放/视频解码)。
  void onRemoteFrame(const QString &kind, const QString &codec,
                     const QByteArray &payload);
  // WebRTC 对端 PCM16 播放(与帧通道同播放器)。
  void playRemotePcm(const QByteArray &pcm16Le);

private:
  struct Impl;
  Engine *engine_;
  WebRtcSessions *webrtc_ = nullptr;
  Impl *impl_;
  bool running_ = false;
  bool video_ = false;
  bool muted_ = false;
  bool cameraOff_ = false;
  QString configKey_;
  QString status_;
  void publishStatus();
  friend struct Impl;
};
