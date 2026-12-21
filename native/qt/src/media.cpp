#include "media.h"

#include <QBuffer>
#include <QDateTime>
#include <QGuiApplication>
#include <QPixmap>
#include <QScreen>

#include "engine.h"
#include "webrtc_sessions.h"

#ifdef LL_HAVE_QT_MULTIMEDIA
#include <QAudioDevice>
#include <QAudioFormat>
#include <QAudioSink>
#include <QAudioSource>
#include <QCamera>
#include <QIODevice>
#include <QMediaCaptureSession>
#include <QMediaDevices>
#include <QVideoFrame>
#include <QVideoSink>
#endif

namespace {

QByteArray encodeJpeg(const QImage &image, int quality) {
  QByteArray bytes;
  QBuffer buffer(&bytes);
  buffer.open(QIODevice::WriteOnly);
  image.save(&buffer, "JPG", quality);
  return bytes;
}

} // namespace

// ---------------------------------------------------------------- 截屏
ScreenCapture::ScreenCapture(Engine *engine, QObject *parent)
    : QObject(parent), engine_(engine) {
  timer_.setTimerType(Qt::PreciseTimer);
  connect(&timer_, &QTimer::timeout, this, &ScreenCapture::grabOnce);
}

void ScreenCapture::noteFailure(const QString &reason) {
  ++failed_;
  ++consecutiveFailures_;
  lastError_ = reason;
  status_ = QStringLiteral("画面未送达:%1(已投递 %2 帧 · 失败 %3 帧)")
                .arg(reason)
                .arg(sent_)
                .arg(failed_);
}

void ScreenCapture::setConfig(int maxWidth, int maxHeight, int fps) {
  maxWidth_ = qMax(160, maxWidth);
  maxHeight_ = qMax(120, maxHeight);
  timer_.setInterval(1000 / qBound(1, fps, 15));
}

void ScreenCapture::start() {
  if (timer_.isActive())
    return;
  if (timer_.interval() <= 0)
    timer_.setInterval(1000 / 10);
  // 每会话计数清零(sequence 不清:内核要求单调递增,
  // 跨会话继续涨才不会被当旧帧丢弃)。
  sent_ = 0;
  failed_ = 0;
  consecutiveFailures_ = 0;
  blackStreak_ = 0;
  lastError_.clear();
  status_ = QStringLiteral("屏幕共享启动中…");
  timer_.start();
  grabOnce();
}

void ScreenCapture::stop() {
  timer_.stop();
  status_.clear();
}

void ScreenCapture::grabOnce() {
  QScreen *screen = QGuiApplication::primaryScreen();
  if (!screen) {
    noteFailure(QStringLiteral("截屏不可用:未找到显示器"));
    return;
  }
  // grabWindow(0)=主显示器整屏(多屏只共享主屏,状态里注明)。
  // Wayland 合成器通常拒绝,空图如实报错;Windows 锁屏/UAC
  // 安全桌面时返回全黑图,靠下方全黑检测提示,不发假成功。
  const QPixmap pixmap = screen->grabWindow(0);
  if (pixmap.isNull() || pixmap.width() <= 0 || pixmap.height() <= 0) {
    noteFailure(QStringLiteral(
        "截屏失败:系统未返回画面(Wayland 下需门户授权,暂不支持)"));
    return;
  }
  QImage image = pixmap.toImage();
  // 全黑检测:16×9 网格采样,连续约 3 秒全黑判定锁屏/UAC
  // 安全桌面/受保护内容(单帧全黑可能是真黑屏,不误报)。
  bool allBlack = true;
  for (int gy = 0; gy < 9 && allBlack; ++gy) {
    for (int gx = 0; gx < 16; ++gx) {
      const QRgb px = image.pixel(image.width() * (gx * 2 + 1) / 32,
                                  image.height() * (gy * 2 + 1) / 18);
      if (qRed(px) > 8 || qGreen(px) > 8 || qBlue(px) > 8) {
        allBlack = false;
        break;
      }
    }
  }
  blackStreak_ = allBlack ? blackStreak_ + 1 : 0;
  if (image.width() > maxWidth_ || image.height() > maxHeight_) {
    image = image.scaled(maxWidth_, maxHeight_, Qt::KeepAspectRatio,
                         Qt::SmoothTransformation);
  }
  if (image.format() != QImage::Format_RGB888)
    image = image.convertToFormat(QImage::Format_RGB888);
  // WebRTC I420/VP8 先吃帧;真连通后停 JPEG 上行省带宽,
  // 状态据 WebRtcSessions 文案显示,不报假共享。
  if (webrtc_ != nullptr) {
    webrtc_->onCaptureImage(image, timer_.interval());
    if (!webrtc_->shouldSendRemoteJpeg()) {
      ++sent_;
      consecutiveFailures_ = 0;
      status_ = QStringLiteral("屏幕共享中:%1×%2 · %3 · 已投递 %4 帧")
                    .arg(image.width())
                    .arg(image.height())
                    .arg(webrtc_->remoteStatus())
                    .arg(sent_);
      if (blackStreak_ >= 30)
        status_ += QStringLiteral(
            " · 画面持续全黑:可能已锁屏/UAC 安全桌面/受保护内容,"
            "对方看到的是黑屏");
      return;
    }
  }
  const QByteArray jpeg = encodeJpeg(image, 70);
  if (jpeg.isEmpty()) {
    noteFailure(QStringLiteral("截屏 JPEG 编码失败"));
    return;
  }
  QString transport;
  const QString error = engine_->remoteSendMediaFrame(
      jpeg, image.width(), image.height(), ++sequence_, &transport);
  if (!error.isEmpty()) {
    noteFailure(error);
    return;
  }
  ++sent_;
  consecutiveFailures_ = 0;
  const QString route = transport == QStringLiteral("direct")
                            ? QStringLiteral("局域网直连")
                        : transport == QStringLiteral("relay")
                            ? QStringLiteral("中转")
                            : transport;
  status_ = QStringLiteral("屏幕共享中:%1×%2 · %3 · 已投递 %4 帧")
                .arg(image.width())
                .arg(image.height())
                .arg(route.isEmpty() ? QStringLiteral("已投递") : route)
                .arg(sent_);
  if (failed_ > 0)
    status_ += QStringLiteral(" · 失败 %1 帧").arg(failed_);
  if (blackStreak_ >= 30)
    status_ += QStringLiteral(
        " · 画面持续全黑:可能已锁屏/UAC 安全桌面/受保护内容,"
        "对方看到的是黑屏");
}

// ---------------------------------------------------------------- 通话
struct CallMedia::Impl {
#ifdef LL_HAVE_QT_MULTIMEDIA
  QAudioSource *source = nullptr;
  QIODevice *sourceDevice = nullptr;
  QAudioSink *sink = nullptr;
  QIODevice *sinkDevice = nullptr;
  QCamera *camera = nullptr;
  QMediaCaptureSession *session = nullptr;
  QVideoSink *videoSink = nullptr;
  QByteArray micBuffer;
  qint64 lastVideoAtMs = 0;
  QString audioError;
  QString cameraError;
  bool sendingAudio = false;
  bool sendingVideo = false;
#endif
};

CallMedia::CallMedia(Engine *engine, QObject *parent)
    : QObject(parent), engine_(engine), impl_(new Impl) {}

CallMedia::~CallMedia() {
  stopAll();
  delete impl_;
}

void CallMedia::publishStatus() {
#ifndef LL_HAVE_QT_MULTIMEDIA
  status_ = QStringLiteral(
      "本机构建未带 Qt Multimedia,通话媒体不可用(信令仍通)");
#else
  QStringList parts;
  if (!impl_->audioError.isEmpty())
    parts << QStringLiteral("麦克风不可用:%1").arg(impl_->audioError);
  else if (muted_)
    parts << QStringLiteral("已静音(不发送音频)");
  else if (impl_->sendingAudio)
    parts << QStringLiteral("麦克风采集中");
  else
    parts << QStringLiteral("麦克风启动中");
  if (video_) {
    if (cameraOff_)
      parts << QStringLiteral("摄像头已关闭");
    else if (!impl_->cameraError.isEmpty())
      parts << QStringLiteral("摄像头不可用:%1").arg(impl_->cameraError);
    else if (impl_->sendingVideo)
      parts << QStringLiteral("摄像头采集中");
    else
      parts << QStringLiteral("摄像头启动中");
  }
  if (webrtc_ != nullptr && !webrtc_->callStatus().isEmpty())
    parts << webrtc_->callStatus();
  status_ = parts.join(QStringLiteral(" · "));
#endif
}

void CallMedia::sync(const QString &state, bool video, bool muted,
                     bool cameraOff) {
  if (state != QStringLiteral("connecting") &&
      state != QStringLiteral("active")) {
    if (running_)
      stopAll();
    return;
  }
  video_ = video;
  muted_ = muted;
  cameraOff_ = cameraOff;
  const QString key = QStringLiteral("%1|%2").arg(video).arg(cameraOff);
  if (running_ && key == configKey_) {
    publishStatus();
    return;
  }
  configKey_ = key;
  running_ = true;
#ifdef LL_HAVE_QT_MULTIMEDIA
  // ---- 麦克风 PCM16 16k 单声道 ----
  if (!impl_->source) {
    const QAudioDevice input = QMediaDevices::defaultAudioInput();
    if (input.isNull()) {
      impl_->audioError = QStringLiteral("未找到麦克风设备");
    } else {
      QAudioFormat format;
      format.setSampleRate(16000);
      format.setChannelCount(1);
      format.setSampleFormat(QAudioFormat::Int16);
      if (!input.isFormatSupported(format)) {
        impl_->audioError =
            QStringLiteral("麦克风不支持 PCM16 16k 单声道");
      } else {
        impl_->audioError.clear();
        impl_->source = new QAudioSource(input, format, this);
        impl_->sourceDevice = impl_->source->start();
        if (!impl_->sourceDevice) {
          impl_->audioError = QStringLiteral("麦克风启动失败");
        } else {
          connect(impl_->sourceDevice, &QIODevice::readyRead, this,
                  [this] {
                    impl_->micBuffer += impl_->sourceDevice->readAll();
                    // 20ms/帧 = 320 采样 = 640 字节。
                    while (impl_->micBuffer.size() >= 640) {
                      const QByteArray frame = impl_->micBuffer.left(640);
                      impl_->micBuffer.remove(0, 640);
                      if (muted_ || !running_)
                        continue;
                      // WebRTC 已连通走 PC 音频轨。
                      if (webrtc_ != nullptr &&
                          webrtc_->sendCallAudio(frame)) {
                        impl_->sendingAudio = true;
                        continue;
                      }
                      const QString error = engine_->callSendMediaFrame(
                          QStringLiteral("audio"),
                          QStringLiteral("pcm16"), frame);
                      impl_->sendingAudio = error.isEmpty();
                      if (!error.isEmpty() &&
                          error != QStringLiteral("muted") &&
                          error != QStringLiteral("notInCall"))
                        impl_->audioError =
                            QStringLiteral("音频帧未送达:%1").arg(error);
                    }
                    publishStatus();
                  });
        }
      }
    }
  }
  // ---- 摄像头 JPEG 视频帧 ----
  if (video && !cameraOff) {
    if (!impl_->camera) {
      const QCameraDevice device = QMediaDevices::defaultVideoInput();
      if (device.isNull()) {
        impl_->cameraError = QStringLiteral("未找到摄像头设备");
      } else {
        impl_->cameraError.clear();
        impl_->camera = new QCamera(device, this);
        impl_->session = new QMediaCaptureSession(this);
        impl_->videoSink = new QVideoSink(this);
        impl_->session->setCamera(impl_->camera);
        impl_->session->setVideoSink(impl_->videoSink);
        connect(impl_->videoSink, &QVideoSink::videoFrameChanged, this,
                [this](const QVideoFrame &frame) {
                  if (!running_ || cameraOff_ || !frame.isValid())
                    return;
                  const qint64 now =
                      QDateTime::currentMSecsSinceEpoch();
                  if (now - impl_->lastVideoAtMs < 100)
                    return; // 约 10fps
                  impl_->lastVideoAtMs = now;
                  QImage image = frame.toImage();
                  if (image.isNull())
                    return;
                  if (image.width() > 640 || image.height() > 480)
                    image = image.scaled(640, 480, Qt::KeepAspectRatio,
                                         Qt::SmoothTransformation);
                  // WebRTC 已连通走 VP8,JPEG 停发。
                  if (webrtc_ != nullptr &&
                      webrtc_->onCameraImage(image)) {
                    impl_->sendingVideo = true;
                    publishStatus();
                    return;
                  }
                  const QByteArray jpeg = encodeJpeg(image, 60);
                  if (jpeg.isEmpty())
                    return;
                  const QString error = engine_->callSendMediaFrame(
                      QStringLiteral("video"), QStringLiteral("jpeg"),
                      jpeg, image.width(), image.height());
                  impl_->sendingVideo = error.isEmpty();
                  if (!error.isEmpty() &&
                      error != QStringLiteral("cameraOff") &&
                      error != QStringLiteral("notInCall"))
                    impl_->cameraError =
                        QStringLiteral("视频帧未送达:%1").arg(error);
                  publishStatus();
                });
        connect(impl_->camera, &QCamera::errorOccurred, this,
                [this](QCamera::Error, const QString &text) {
                  impl_->cameraError = text;
                  publishStatus();
                });
        impl_->camera->start();
      }
    }
  } else if (impl_->camera) {
    impl_->camera->stop();
    delete impl_->session;
    impl_->session = nullptr;
    delete impl_->videoSink;
    impl_->videoSink = nullptr;
    delete impl_->camera;
    impl_->camera = nullptr;
    impl_->sendingVideo = false;
  }
#endif
  publishStatus();
}

void CallMedia::stopAll() {
  running_ = false;
  configKey_.clear();
#ifdef LL_HAVE_QT_MULTIMEDIA
  if (impl_->source) {
    impl_->source->stop();
    delete impl_->source;
    impl_->source = nullptr;
    impl_->sourceDevice = nullptr;
  }
  if (impl_->sink) {
    impl_->sink->stop();
    delete impl_->sink;
    impl_->sink = nullptr;
    impl_->sinkDevice = nullptr;
  }
  if (impl_->camera) {
    impl_->camera->stop();
    delete impl_->session;
    impl_->session = nullptr;
    delete impl_->videoSink;
    impl_->videoSink = nullptr;
    delete impl_->camera;
    impl_->camera = nullptr;
  }
  impl_->micBuffer.clear();
  impl_->sendingAudio = false;
  impl_->sendingVideo = false;
#endif
  status_.clear();
}

void CallMedia::onRemoteFrame(const QString &kind, const QString &codec,
                              const QByteArray &payload) {
  if (kind == QStringLiteral("video") &&
      codec == QStringLiteral("jpeg")) {
    QImage image;
    if (image.loadFromData(payload, "JPG") && onRemoteVideo)
      onRemoteVideo(image);
    return;
  }
  if (kind != QStringLiteral("audio") ||
      codec != QStringLiteral("pcm16")) {
    status_ = QStringLiteral("对方媒体编码 %1/%2 本机暂不支持播放")
                  .arg(kind, codec);
    return;
  }
#ifdef LL_HAVE_QT_MULTIMEDIA
  if (!impl_->sink) {
    const QAudioDevice output = QMediaDevices::defaultAudioOutput();
    if (output.isNull()) {
      impl_->audioError = QStringLiteral("未找到扬声器设备");
      publishStatus();
      return;
    }
    QAudioFormat format;
    format.setSampleRate(16000);
    format.setChannelCount(1);
    format.setSampleFormat(QAudioFormat::Int16);
    impl_->sink = new QAudioSink(output, format, this);
    impl_->sinkDevice = impl_->sink->start();
    if (!impl_->sinkDevice) {
      impl_->audioError = QStringLiteral("扬声器启动失败");
      publishStatus();
      return;
    }
  }
  if (impl_->sinkDevice)
    impl_->sinkDevice->write(payload);
#else
  Q_UNUSED(payload);
#endif
}

void CallMedia::playRemotePcm(const QByteArray &pcm16Le) {
  onRemoteFrame(QStringLiteral("audio"), QStringLiteral("pcm16"),
                pcm16Le);
}
