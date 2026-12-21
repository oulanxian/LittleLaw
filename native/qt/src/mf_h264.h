#pragma once
// Windows Media Foundation H264 硬解 + 硬编(3.1.0)。
//
// 解码:主控远控画面/通话对端视频的 Annex-B 样本 ->
// NV12 -> QImage。
// 编码:被控截屏/通话摄像头 I420 -> NV12 -> Annex-B AU,
// 与 iOS 主控期望的 H264 对齐(此前 Windows 被控走
// libvpx VP8 软编,安装包未带 libvpx.dll、系统也没有,
// send_video_i420 恒 UNSUPPORTED,远控无画面)。
// 编码器选择:MFTEnumEx 硬件编码 MFT 优先(异步 MFT
// 以事件泵驱动),枚举/激活/配置任一步失败回退系统
// CMSH264EncoderMFT(同步);backendName() 如实标注实际
// 后端,不把软件编码冒充硬编。
//
// 仅 Windows 真实现(CMake WIN32 链 mfplat(延迟加载)/
// mfuuid/strmiids/wmcodecdspuuid/ole32);非 Windows 为
// 不可用桩(start/encode 返回详细原因),调用方回退
// VP8 软编(Linux 系统 libvpx),不假装能编。
#include <QByteArray>
#include <QImage>
#include <QString>

class MfH264Decoder {
public:
  MfH264Decoder();
  ~MfH264Decoder();
  MfH264Decoder(const MfH264Decoder &) = delete;
  MfH264Decoder &operator=(const MfH264Decoder &) = delete;

  // 启动 MFT 解码器;成功返回空串,失败返回详细原因
  // (含 HRESULT)。nominal 尺寸仅作初始协商,实际以
  // 码流 SPS 为准(format change 时自动重协商)。
  QString start(int nominalWidth, int nominalHeight);
  bool isRunning() const { return running_; }
  // 喂一帧 Annex-B 样本;有新画面时 *outImage 非空。
  // 返回空串=正常(可能暂无输出),否则错误原因。
  QString feed(const QByteArray &annexB, QImage *outImage);
  void stop();

private:
  struct Impl;
  Impl *impl_ = nullptr;
  bool running_ = false;
};

class MfH264Encoder {
public:
  MfH264Encoder();
  ~MfH264Encoder();
  MfH264Encoder(const MfH264Encoder &) = delete;
  MfH264Encoder &operator=(const MfH264Encoder &) = delete;

  // 启动编码器(硬件 MFT 优先,CMS 软件 MFT 兜底)。
  // fps/bitrateBps <=0 时取 15fps / 按分辨率估算码率。
  // 成功返回空串,失败返回详细原因(含 HRESULT 与已试
  // 后端),调用方据此明确报错上屏,不静默无画面。
  QString start(int width, int height, int fps, int bitrateBps);
  bool isRunning() const { return running_; }
  // 实际后端:硬件 MFT 友好名 / "CMSH264EncoderMFT(软件)"。
  QString backendName() const { return backendName_; }
  bool hardware() const { return hardware_; }
  // 喂一帧 I420 紧凑平面(偶数尺寸);尺寸与 start 不符
  // 时自动以新尺寸重启编码器。*annexB 为一帧 Annex-B AU
  // (关键帧含 SPS/PPS);编码器缓冲(异步 MFT 等输入
  // 事件)时 *annexB 为空且返回空串,下一帧再取。
  // 返回非空=编码失败原因。
  QString encodeI420(const QByteArray &i420, int width, int height,
                     int durationMs, QByteArray *annexB,
                     bool *keyframe = nullptr);
  // 请求下一帧关键帧(对端 PLI/首帧/尺寸变化时)。
  void requestKeyframe();
  void stop();

private:
  struct Impl;
  Impl *impl_ = nullptr;
  bool running_ = false;
  bool hardware_ = false;
  QString backendName_;
};
