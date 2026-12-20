#pragma once
// 真实媒体采集(Qt 壳):
// - ScreenCapture:QScreen::grabWindow 截屏 -> 降采样 ->
//   JPEG -> Engine::remoteSendMediaFrame(codec=jpeg,内核
//   自动投递,主控 frameLatest 取帧)。Wayland 下 grabWindow
//   可能返回空图,如实报错进 status,不发假帧。
// - CallMedia:Qt Multimedia 可用时 QAudioSource 采 PCM16
//   16k 单声道 -> call.sendMediaFrame{audio,pcm16},
//   QAudioSink 播放对端 callMediaFrame 音频;摄像头
//   QCamera+QVideoSink 取帧 -> JPEG 视频帧。构建未带
//   Multimedia 时同 API 桩,status 如实标注不可用。
#include <QImage>
#include <QObject>
#include <QString>
#include <QTimer>

#include <functional>

class Engine;

class ScreenCapture : public QObject {
  Q_OBJECT
public:
  explicit ScreenCapture(Engine *engine, QObject *parent = nullptr);
  void setConfig(int maxWidth, int maxHeight, int fps);
  void start();
  void stop();
  bool isCapturing() const { return timer_.isActive(); }
  QString status() const { return status_; }
  qint64 sentFrames() const { return sent_; }

private:
  void grabOnce();
  Engine *engine_;
  QTimer timer_;
  int maxWidth_ = 1280;
  int maxHeight_ = 720;
  qint64 sequence_ = 0;
  qint64 sent_ = 0;
  QString status_;
};

class CallMedia : public QObject {
  Q_OBJECT
public:
  explicit CallMedia(Engine *engine, QObject *parent = nullptr);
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

private:
  struct Impl;
  Engine *engine_;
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
