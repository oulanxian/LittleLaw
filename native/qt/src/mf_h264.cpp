#include "mf_h264.h"

#ifdef _WIN32

// windows.h 必须在 MF 头之前(HRESULT/DWORD/GUID/TRUE 等
// 基础类型);NOMINMAX 防 min/max 宏污染 Qt/STL。
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <excpt.h> // EXCEPTION_EXECUTE_HANDLER(mfStartupGuarded 的 SEH)

// CODECAPI_AVLowLatencyMode 只在 codecapi.h 声明
// (GUID 在 strmiids.lib,CMake 已链);缺它 MSVC 直接
// C2065 未声明标识符——3.1.0 Windows CI 首跑即栽于此。
#include <codecapi.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <mftransform.h>
#include <objbase.h>
#include <wmcodecdsp.h>

#include <cstdint>
#include <cstring>

namespace {

QString hrText(const char *what, HRESULT hr) {
  return QStringLiteral("%1 失败:HRESULT 0x%2")
      .arg(QString::fromUtf8(what))
      .arg(static_cast<quint32>(hr), 8, 16, QLatin1Char('0'));
}

// mfplat.dll 经 /DELAYLOAD 延迟加载(见 CMakeLists):Windows
// Server 未装 Media Foundation 角色功能、N 版无 Media
// Feature Pack 时系统没有 mfplat.dll,首次 MF 调用由
// delay-load helper 抛 SEH(0xC06D007E 模块未找到)。捕获后
// 返回 HRESULT,调用方如实报错并回退 JPEG,而不是进程在
// loader 阶段起不来或直接崩。__try 函数内不能有需析构的
// C++ 对象,故单独小函数;MFStartup 是本类第一个 MF 调用,
// 成功后 mfplat.dll 已加载,后续 MF 调用不再触发延迟加载。
HRESULT mfStartupGuarded() {
  __try {
    return MFStartup(MF_VERSION, MFSTARTUP_LITE);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return HRESULT_FROM_WIN32(ERROR_MOD_NOT_FOUND);
  }
}

// NV12 -> QImage(RGB888,BT.601 limited,与 I420 同口径)。
QImage nv12ToImage(const uint8_t *data, int width, int height,
                   int stride) {
  if (data == nullptr || width <= 0 || height <= 0)
    return {};
  QImage image(width, height, QImage::Format_RGB888);
  const uint8_t *yPlane = data;
  const uint8_t *uvPlane = data + stride * height;
  for (int row = 0; row < height; ++row) {
    uint8_t *out = image.scanLine(row);
    const uint8_t *yRow = yPlane + row * stride;
    const uint8_t *uvRow = uvPlane + (row / 2) * stride;
    for (int col = 0; col < width; ++col) {
      const int y = (yRow[col] - 16) * 298;
      const int u = uvRow[(col / 2) * 2] - 128;
      const int v = uvRow[(col / 2) * 2 + 1] - 128;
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

} // namespace

struct MfH264Decoder::Impl {
  IMFTransform *transform = nullptr;
  bool mfStarted = false;
  bool comStarted = false;
  int width = 0;
  int height = 0;
  int stride = 0;
  qint64 timestamp100ns = 0;

  QString negotiateOutput() {
    // 枚举输出类型,选 NV12;尺寸/stride 从类型属性读。
    for (DWORD i = 0;; ++i) {
      IMFMediaType *type = nullptr;
      HRESULT hr = transform->GetOutputAvailableType(0, i, &type);
      if (hr == MF_E_NO_MORE_TYPES)
        break;
      if (FAILED(hr) || type == nullptr)
        return hrText("MF GetOutputAvailableType", hr);
      GUID subtype{};
      type->GetGUID(MF_MT_SUBTYPE, &subtype);
      if (subtype == MFVideoFormat_NV12) {
        hr = transform->SetOutputType(0, type, 0);
        UINT32 w = 0, h = 0;
        MFGetAttributeSize(type, MF_MT_FRAME_SIZE, &w, &h);
        UINT32 strideAttr = 0;
        type->GetUINT32(MF_MT_DEFAULT_STRIDE, &strideAttr);
        type->Release();
        if (FAILED(hr))
          return hrText("MF SetOutputType(NV12)", hr);
        width = static_cast<int>(w);
        height = static_cast<int>(h);
        stride = strideAttr != 0 ? static_cast<int>(strideAttr) : width;
        return {};
      }
      type->Release();
    }
    return QStringLiteral("MF H264 解码器不支持 NV12 输出");
  }
};

MfH264Decoder::MfH264Decoder() : impl_(new Impl) {}

MfH264Decoder::~MfH264Decoder() {
  stop();
  delete impl_;
}

QString MfH264Decoder::start(int nominalWidth, int nominalHeight) {
  if (running_)
    return {};
  HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  impl_->comStarted = SUCCEEDED(hr);
  hr = mfStartupGuarded();
  if (FAILED(hr)) {
    // 失败须清掉已初始化的 COM 并复位状态,否则重试 start()
    // 会重复 CoInitializeEx 且 comStarted 残留。
    stop();
    return hrText(
        "MFStartup(系统可能未装 Media Foundation:"
        "Server 需 Server-Media-Foundation 角色功能,"
        "N 版需 Media Feature Pack)",
        hr);
  }
  impl_->mfStarted = true;
  // 此后任一步失败都 stop() 清理(transform/MF/COM)再返回,
  // 否则重试 start() 会重复 MFStartup/CoInitializeEx 并泄漏
  // transform,running_ 与 mfStarted 状态也不一致。
  auto fail = [this](const QString &message) {
    stop();
    return message;
  };

  hr = CoCreateInstance(CLSID_CMSH264DecoderMFT, nullptr,
                        CLSCTX_INPROC_SERVER, IID_IMFTransform,
                        reinterpret_cast<void **>(&impl_->transform));
  if (FAILED(hr))
    return fail(
        hrText("创建 H264 Decoder MFT(CLSID_CMSH264DecoderMFT)", hr));

  IMFMediaType *inputType = nullptr;
  hr = MFCreateMediaType(&inputType);
  if (FAILED(hr))
    return fail(hrText("MFCreateMediaType", hr));
  inputType->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
  inputType->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_H264);
  MFSetAttributeSize(inputType, MF_MT_FRAME_SIZE,
                     static_cast<UINT32>(qMax(2, nominalWidth)),
                     static_cast<UINT32>(qMax(2, nominalHeight)));
  MFSetAttributeRatio(inputType, MF_MT_FRAME_RATE, 30, 1);
  MFSetAttributeRatio(inputType, MF_MT_PIXEL_ASPECT_RATIO, 1, 1);
  inputType->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
  hr = impl_->transform->SetInputType(0, inputType, 0);
  inputType->Release();
  if (FAILED(hr))
    return fail(hrText("MF SetInputType(H264)", hr));

  const QString negotiateError = impl_->negotiateOutput();
  if (!negotiateError.isEmpty())
    return fail(negotiateError);

  // 低延迟:不等 B 帧重排(远控/通话实时优先)。
  IMFAttributes *attrs = nullptr;
  if (SUCCEEDED(impl_->transform->GetAttributes(&attrs)) &&
      attrs != nullptr) {
    attrs->SetUINT32(CODECAPI_AVLowLatencyMode, TRUE);
    attrs->Release();
  }
  impl_->transform->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
  impl_->transform->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
  running_ = true;
  return {};
}

QString MfH264Decoder::feed(const QByteArray &annexB, QImage *outImage) {
  if (!running_ || impl_->transform == nullptr)
    return QStringLiteral("MF H264 解码器未启动");
  if (outImage != nullptr)
    *outImage = QImage();
  if (annexB.isEmpty())
    return {};

  IMFMediaBuffer *buffer = nullptr;
  HRESULT hr = MFCreateMemoryBuffer(
      static_cast<DWORD>(annexB.size()), &buffer);
  if (FAILED(hr))
    return hrText("MFCreateMemoryBuffer", hr);
  BYTE *dst = nullptr;
  DWORD maxLen = 0, curLen = 0;
  hr = buffer->Lock(&dst, &maxLen, &curLen);
  if (SUCCEEDED(hr)) {
    std::memcpy(dst, annexB.constData(),
                static_cast<size_t>(annexB.size()));
    buffer->SetCurrentLength(static_cast<DWORD>(annexB.size()));
    buffer->Unlock();
  }
  if (FAILED(hr)) {
    buffer->Release();
    return hrText("MF buffer Lock", hr);
  }
  IMFSample *sample = nullptr;
  hr = MFCreateSample(&sample);
  if (FAILED(hr)) {
    buffer->Release();
    return hrText("MFCreateSample", hr);
  }
  sample->AddBuffer(buffer);
  buffer->Release();
  sample->SetSampleTime(impl_->timestamp100ns);
  sample->SetSampleDuration(333333); // 约 30fps
  impl_->timestamp100ns += 333333;

  hr = impl_->transform->ProcessInput(0, sample, 0);
  sample->Release();
  if (hr == MF_E_NOTACCEPTING) {
    // 输入队列满:先排空输出再重试一次,不堆延迟。
    // (排空逻辑与下方共用,此处直接落到排空。)
  } else if (FAILED(hr)) {
    return hrText("MF ProcessInput", hr);
  }

  // 排空输出:取最新一帧。
  for (;;) {
    MFT_OUTPUT_STREAM_INFO info{};
    impl_->transform->GetOutputStreamInfo(0, &info);
    IMFSample *outSample = nullptr;
    IMFMediaBuffer *outBuffer = nullptr;
    const bool providesSamples =
        (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES) != 0;
    if (!providesSamples) {
      const DWORD size = info.cbSize != 0
                             ? info.cbSize
                             : static_cast<DWORD>(impl_->stride *
                                                  impl_->height * 3 / 2);
      if (FAILED(MFCreateMemoryBuffer(size, &outBuffer)) ||
          FAILED(MFCreateSample(&outSample))) {
        if (outBuffer != nullptr)
          outBuffer->Release();
        if (outSample != nullptr)
          outSample->Release();
        return QStringLiteral("MF 输出缓冲创建失败");
      }
      outSample->AddBuffer(outBuffer);
      outBuffer->Release();
    }
    MFT_OUTPUT_DATA_BUFFER out{};
    out.dwStreamID = 0;
    out.pSample = outSample;
    DWORD status = 0;
    hr = impl_->transform->ProcessOutput(0, 1, &out, &status);
    if (hr == MF_E_TRANSFORM_STREAM_CHANGE) {
      if (out.pSample != nullptr)
        out.pSample->Release();
      const QString error = impl_->negotiateOutput();
      if (!error.isEmpty())
        return error;
      continue;
    }
    if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT) {
      if (out.pSample != nullptr)
        out.pSample->Release();
      break;
    }
    if (FAILED(hr)) {
      if (out.pSample != nullptr)
        out.pSample->Release();
      return hrText("MF ProcessOutput", hr);
    }
    if (out.pSample != nullptr) {
      IMFMediaBuffer *contiguous = nullptr;
      if (SUCCEEDED(out.pSample->ConvertToContiguousBuffer(&contiguous)) &&
          contiguous != nullptr) {
        BYTE *src = nullptr;
        DWORD srcMax = 0, srcLen = 0;
        if (SUCCEEDED(contiguous->Lock(&src, &srcMax, &srcLen))) {
          if (outImage != nullptr && impl_->width > 0 &&
              impl_->height > 0) {
            *outImage = nv12ToImage(src, impl_->width, impl_->height,
                                    impl_->stride);
          }
          contiguous->Unlock();
        }
        contiguous->Release();
      }
      out.pSample->Release();
    }
    if (out.pEvents != nullptr)
      out.pEvents->Release();
  }
  return {};
}

void MfH264Decoder::stop() {
  if (impl_->transform != nullptr) {
    impl_->transform->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
    impl_->transform->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
    impl_->transform->Release();
    impl_->transform = nullptr;
  }
  if (impl_->mfStarted) {
    MFShutdown();
    impl_->mfStarted = false;
  }
  if (impl_->comStarted) {
    CoUninitialize();
    impl_->comStarted = false;
  }
  running_ = false;
}

#else // !_WIN32

struct MfH264Decoder::Impl {};
MfH264Decoder::MfH264Decoder() : impl_(new Impl) {}
MfH264Decoder::~MfH264Decoder() { delete impl_; }
QString MfH264Decoder::start(int, int) {
  return QStringLiteral("本平台无 Media Foundation H264 解码器");
}
QString MfH264Decoder::feed(const QByteArray &, QImage *) {
  return QStringLiteral("本平台无 Media Foundation H264 解码器");
}
void MfH264Decoder::stop() { running_ = false; }

#endif
