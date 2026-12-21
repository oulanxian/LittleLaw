#pragma once
// Windows Media Foundation H264 硬解(3.1.0):主控远控
// 画面/通话对端视频的 Annex-B 样本 -> NV12 -> QImage。
// 仅 Windows 编译(CMake WIN32 才加入 mf_h264.cpp 并链
// mfplat(延迟加载)/mfuuid/strmiids/wmcodecdspuuid/ole32);
// Linux 无 H264 解码器,
// WebRtcSessions 如实标注并回退 JPEG,不假装能解。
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
