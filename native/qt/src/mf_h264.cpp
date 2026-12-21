#include "mf_h264.h"

#include <QStringList>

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
// 返回 HRESULT,调用方如实报错诊断,而不是进程在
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


// ------------------------------------------------------------------
// MfH264Encoder:硬件编码 MFT 优先,CMS 软件 MFT 兜底。
// 与 iOS 主控 H264 期望对齐;无 libvpx 打包依赖。
// ------------------------------------------------------------------

namespace {

// Annex-B 起始码扫描:NAL 类型集合 + 是否含 SPS/IDR。
bool annexBNalTypes(const QByteArray &data, bool *hasSps,
                    bool *hasIdr) {
  *hasSps = false;
  *hasIdr = false;
  const auto *p = reinterpret_cast<const uint8_t *>(data.constData());
  const int n = data.size();
  bool found = false;
  for (int i = 0; i + 3 < n; ++i) {
    int header = -1;
    if (p[i] == 0 && p[i + 1] == 0 && p[i + 2] == 1)
      header = i + 3;
    else if (i + 4 < n && p[i] == 0 && p[i + 1] == 0 &&
             p[i + 2] == 0 && p[i + 3] == 1)
      header = i + 4;
    if (header < 0 || header >= n)
      continue;
    found = true;
    const int type = p[header] & 0x1f;
    if (type == 7)
      *hasSps = true;
    if (type == 5)
      *hasIdr = true;
    i = header;
  }
  return found;
}

// 个别硬件 MFT 输出 AVCC(4 字节长度前缀)而非 Annex-B;
// 严格解析成功(长度链恰好走完)才转换,否则原样返回
// 交对端解码器报错,不猜。
QByteArray normalizeToAnnexB(const QByteArray &data) {
  bool hasSps = false, hasIdr = false;
  if (annexBNalTypes(data, &hasSps, &hasIdr))
    return data;
  const auto *p = reinterpret_cast<const uint8_t *>(data.constData());
  const int n = data.size();
  QByteArray out;
  int pos = 0;
  while (pos + 4 <= n) {
    const quint32 len = (static_cast<quint32>(p[pos]) << 24) |
                        (static_cast<quint32>(p[pos + 1]) << 16) |
                        (static_cast<quint32>(p[pos + 2]) << 8) |
                        static_cast<quint32>(p[pos + 3]);
    if (len == 0 || pos + 4 + static_cast<int>(len) > n)
      return data;
    out.append("\x00\x00\x00\x01", 4);
    out.append(data.constData() + pos + 4, static_cast<int>(len));
    pos += 4 + static_cast<int>(len);
  }
  return pos == n && !out.isEmpty() ? out : data;
}

// I420 紧凑平面 -> NV12(Y 平面 + UV 交织),尺寸偶数。
QByteArray i420ToNv12(const QByteArray &i420, int width, int height) {
  const int ySize = width * height;
  const int uvSize = ySize / 4;
  if (i420.size() < ySize + 2 * uvSize)
    return {};
  QByteArray nv12(ySize + 2 * uvSize, Qt::Uninitialized);
  char *dst = nv12.data();
  std::memcpy(dst, i420.constData(), static_cast<size_t>(ySize));
  const char *u = i420.constData() + ySize;
  const char *v = u + uvSize;
  char *uv = dst + ySize;
  for (int i = 0; i < uvSize; ++i) {
    uv[i * 2] = u[i];
    uv[i * 2 + 1] = v[i];
  }
  return nv12;
}

} // namespace

struct MfH264Encoder::Impl {
  IMFTransform *transform = nullptr;
  IMFActivate *activate = nullptr; // 硬件 MFT 激活对象(需 ShutdownObject)
  IMFMediaEventGenerator *eventGen = nullptr;
  ICodecAPI *codecApi = nullptr;
  bool mfStarted = false;
  bool comStarted = false;
  bool async = false;
  int width = 0;
  int height = 0;
  int fps = 15;
  int bitrateBps = 0;
  qint64 timestamp100ns = 0;
  qint64 frameCount = 0;
  bool forceKeyframeNext = true;
  int needInputCredits = 0;
  QByteArray pendingNv12; // 异步 MFT 待提交最新帧(旧帧直接覆盖)
  int pendingDurationMs = 100;
  QByteArray sequenceHeader; // SPS/PPS(Annex-B),关键帧缺 SPS 时前置

  void setCodecUi4(const GUID &guid, ULONG value) {
    if (codecApi == nullptr)
      return;
    VARIANT var;
    VariantInit(&var);
    var.vt = VT_UI4;
    var.ulVal = value;
    codecApi->SetValue(&guid, &var); // best-effort,失败不挡编码
    VariantClear(&var);
  }
  void setCodecBool(const GUID &guid, bool value) {
    if (codecApi == nullptr)
      return;
    VARIANT var;
    VariantInit(&var);
    var.vt = VT_BOOL;
    var.boolVal = value ? VARIANT_TRUE : VARIANT_FALSE;
    codecApi->SetValue(&guid, &var);
    VariantClear(&var);
  }

  // 配置已创建的 transform(输出类型先于输入类型,H264
  // 编码 MFT 的要求)。失败返回原因,调用方释放后试下一后端。
  QString configure() {
    IMFAttributes *attrs = nullptr;
    if (SUCCEEDED(transform->GetAttributes(&attrs)) && attrs != nullptr) {
      UINT32 asyncFlag = 0;
      if (SUCCEEDED(attrs->GetUINT32(MF_TRANSFORM_ASYNC, &asyncFlag)) &&
          asyncFlag != 0) {
        async = true;
        // 异步 MFT 必须解锁,否则 ProcessInput/Output 返回
        // MF_E_TRANSFORM_ASYNC_LOCKED。
        attrs->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK, TRUE);
      }
      attrs->Release();
    }
    if (async) {
      const HRESULT hr = transform->QueryInterface(
          IID_IMFMediaEventGenerator,
          reinterpret_cast<void **>(&eventGen));
      if (FAILED(hr))
        return hrText("异步编码 MFT 取 IMFMediaEventGenerator", hr);
    }

    // ---- 输出类型 H264(Constrained Baseline 对齐 SDP
    // profile-level-id=42001f 与 iOS VideoToolbox) ----
    auto makeOutputType = [this](bool withProfile,
                                 IMFMediaType **out) -> HRESULT {
      IMFMediaType *type = nullptr;
      HRESULT hr = MFCreateMediaType(&type);
      if (FAILED(hr))
        return hr;
      type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
      type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_H264);
      MFSetAttributeSize(type, MF_MT_FRAME_SIZE,
                         static_cast<UINT32>(width),
                         static_cast<UINT32>(height));
      MFSetAttributeRatio(type, MF_MT_FRAME_RATE,
                          static_cast<UINT32>(fps), 1);
      MFSetAttributeRatio(type, MF_MT_PIXEL_ASPECT_RATIO, 1, 1);
      type->SetUINT32(MF_MT_INTERLACE_MODE,
                      MFVideoInterlace_Progressive);
      type->SetUINT32(MF_MT_AVG_BITRATE,
                      static_cast<UINT32>(bitrateBps));
      if (withProfile)
        type->SetUINT32(MF_MT_MPEG2_PROFILE,
                        static_cast<UINT32>(eAVEncH264VProfile_Base));
      *out = type;
      return S_OK;
    };
    IMFMediaType *outputType = nullptr;
    HRESULT hr = makeOutputType(true, &outputType);
    if (FAILED(hr))
      return hrText("MFCreateMediaType(H264 输出)", hr);
    hr = transform->SetOutputType(0, outputType, 0);
    outputType->Release();
    if (FAILED(hr)) {
      // 个别硬件 MFT 不接受 profile 属性,去掉重试。
      hr = makeOutputType(false, &outputType);
      if (SUCCEEDED(hr)) {
        hr = transform->SetOutputType(0, outputType, 0);
        outputType->Release();
      }
      if (FAILED(hr))
        return hrText("MF 编码 SetOutputType(H264)", hr);
    }

    // ---- 输入类型 NV12 ----
    auto makeInputType = [this](bool withStride,
                                IMFMediaType **out) -> HRESULT {
      IMFMediaType *type = nullptr;
      HRESULT hr = MFCreateMediaType(&type);
      if (FAILED(hr))
        return hr;
      type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
      type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12);
      MFSetAttributeSize(type, MF_MT_FRAME_SIZE,
                         static_cast<UINT32>(width),
                         static_cast<UINT32>(height));
      MFSetAttributeRatio(type, MF_MT_FRAME_RATE,
                          static_cast<UINT32>(fps), 1);
      MFSetAttributeRatio(type, MF_MT_PIXEL_ASPECT_RATIO, 1, 1);
      type->SetUINT32(MF_MT_INTERLACE_MODE,
                      MFVideoInterlace_Progressive);
      if (withStride)
        type->SetUINT32(MF_MT_DEFAULT_STRIDE,
                        static_cast<UINT32>(width));
      *out = type;
      return S_OK;
    };
    IMFMediaType *inputType = nullptr;
    hr = makeInputType(true, &inputType);
    if (FAILED(hr))
      return hrText("MFCreateMediaType(NV12 输入)", hr);
    hr = transform->SetInputType(0, inputType, 0);
    inputType->Release();
    if (FAILED(hr)) {
      hr = makeInputType(false, &inputType);
      if (SUCCEEDED(hr)) {
        hr = transform->SetInputType(0, inputType, 0);
        inputType->Release();
      }
      if (FAILED(hr))
        return hrText("MF 编码 SetInputType(NV12)", hr);
    }

    // ICodecAPI 实时参数(best-effort):低延迟、CBR、
    // 码率、GOP 约 4 秒。取不到不挡编码。
    if (SUCCEEDED(transform->QueryInterface(
            __uuidof(ICodecAPI),
            reinterpret_cast<void **>(&codecApi))) &&
        codecApi != nullptr) {
      setCodecBool(CODECAPI_AVLowLatencyMode, true);
      setCodecUi4(CODECAPI_AVEncCommonRateControlMode,
                  static_cast<ULONG>(eAVEncCommonRateControlMode_CBR));
      setCodecUi4(CODECAPI_AVEncCommonMeanBitRate,
                  static_cast<ULONG>(bitrateBps));
      setCodecUi4(CODECAPI_AVEncMPVGOPSize,
                  static_cast<ULONG>(qMax(15, fps * 4)));
    }
    refreshSequenceHeader();
    transform->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
    transform->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
    return {};
  }

  void refreshSequenceHeader() {
    IMFMediaType *type = nullptr;
    if (FAILED(transform->GetOutputCurrentType(0, &type)) ||
        type == nullptr)
      return;
    UINT32 size = 0;
    if (SUCCEEDED(type->GetBlobSize(MF_MT_MPEG_SEQUENCE_HEADER,
                                    &size)) &&
        size > 0) {
      QByteArray blob(static_cast<int>(size), Qt::Uninitialized);
      if (SUCCEEDED(type->GetBlob(
              MF_MT_MPEG_SEQUENCE_HEADER,
              reinterpret_cast<BYTE *>(blob.data()), size, &size)))
        sequenceHeader = normalizeToAnnexB(blob.left(
            static_cast<int>(size)));
    }
    type->Release();
  }

  void releaseTransform() {
    if (eventGen != nullptr) {
      eventGen->Release();
      eventGen = nullptr;
    }
    if (codecApi != nullptr) {
      codecApi->Release();
      codecApi = nullptr;
    }
    if (transform != nullptr) {
      transform->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
      transform->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
      transform->Release();
      transform = nullptr;
    }
    if (activate != nullptr) {
      activate->ShutdownObject();
      activate->Release();
      activate = nullptr;
    }
    async = false;
    needInputCredits = 0;
    pendingNv12.clear();
    sequenceHeader.clear();
  }

  // 提交一帧 NV12。MF_E_NOTACCEPTING 原样返回供上层排空重试。
  HRESULT submitNv12(const QByteArray &nv12, int durationMs) {
    if (forceKeyframeNext) {
      setCodecUi4(CODECAPI_AVEncVideoForceKeyFrame, 1);
      forceKeyframeNext = false;
    }
    IMFMediaBuffer *buffer = nullptr;
    HRESULT hr = MFCreateMemoryBuffer(
        static_cast<DWORD>(nv12.size()), &buffer);
    if (FAILED(hr))
      return hr;
    BYTE *dst = nullptr;
    DWORD maxLen = 0, curLen = 0;
    hr = buffer->Lock(&dst, &maxLen, &curLen);
    if (SUCCEEDED(hr)) {
      std::memcpy(dst, nv12.constData(),
                  static_cast<size_t>(nv12.size()));
      buffer->SetCurrentLength(static_cast<DWORD>(nv12.size()));
      buffer->Unlock();
    }
    if (FAILED(hr)) {
      buffer->Release();
      return hr;
    }
    IMFSample *sample = nullptr;
    hr = MFCreateSample(&sample);
    if (FAILED(hr)) {
      buffer->Release();
      return hr;
    }
    sample->AddBuffer(buffer);
    buffer->Release();
    const qint64 duration100ns =
        static_cast<qint64>(qMax(1, durationMs)) * 10000;
    sample->SetSampleTime(timestamp100ns);
    sample->SetSampleDuration(duration100ns);
    timestamp100ns += duration100ns;
    hr = transform->ProcessInput(0, sample, 0);
    sample->Release();
    return hr;
  }

  // 取一帧输出 AU。返回空串=正常(*annexB 可能为空=
  // 暂无输出);同步 MFT 循环排空取最新帧,异步 MFT
  // 每次 HaveOutput 只取一帧(不阻塞等)。
  QString drainOne(QByteArray *annexB, bool *keyframe, bool loop) {
    for (;;) {
      MFT_OUTPUT_STREAM_INFO info{};
      transform->GetOutputStreamInfo(0, &info);
      IMFSample *outSample = nullptr;
      IMFMediaBuffer *outBuffer = nullptr;
      const bool providesSamples =
          (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES) != 0;
      if (!providesSamples) {
        const DWORD size =
            info.cbSize != 0
                ? info.cbSize
                : static_cast<DWORD>(width * height);
        if (FAILED(MFCreateMemoryBuffer(size, &outBuffer)) ||
            FAILED(MFCreateSample(&outSample))) {
          if (outBuffer != nullptr)
            outBuffer->Release();
          if (outSample != nullptr)
            outSample->Release();
          return QStringLiteral("MF 编码输出缓冲创建失败");
        }
        outSample->AddBuffer(outBuffer);
        outBuffer->Release();
      }
      MFT_OUTPUT_DATA_BUFFER out{};
      out.dwStreamID = 0;
      out.pSample = outSample;
      DWORD status = 0;
      const HRESULT hr = transform->ProcessOutput(0, 1, &out, &status);
      if (out.pEvents != nullptr)
        out.pEvents->Release();
      if (hr == MF_E_TRANSFORM_STREAM_CHANGE) {
        if (out.pSample != nullptr)
          out.pSample->Release();
        refreshSequenceHeader();
        if (!loop)
          return {};
        continue;
      }
      if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT) {
        if (out.pSample != nullptr)
          out.pSample->Release();
        return {};
      }
      if (FAILED(hr)) {
        if (out.pSample != nullptr)
          out.pSample->Release();
        return hrText("MF 编码 ProcessOutput", hr);
      }
      if (out.pSample != nullptr) {
        IMFMediaBuffer *contiguous = nullptr;
        if (SUCCEEDED(out.pSample->ConvertToContiguousBuffer(
                &contiguous)) &&
            contiguous != nullptr) {
          BYTE *src = nullptr;
          DWORD srcMax = 0, srcLen = 0;
          if (SUCCEEDED(contiguous->Lock(&src, &srcMax, &srcLen)) &&
              srcLen > 0) {
            QByteArray au = normalizeToAnnexB(QByteArray(
                reinterpret_cast<const char *>(src),
                static_cast<int>(srcLen)));
            bool hasSps = false, hasIdr = false;
            annexBNalTypes(au, &hasSps, &hasIdr);
            if (hasIdr && !hasSps) {
              if (sequenceHeader.isEmpty())
                refreshSequenceHeader();
              if (!sequenceHeader.isEmpty())
                au = sequenceHeader + au;
            }
            *annexB = au;
            if (keyframe != nullptr)
              *keyframe = hasIdr;
            contiguous->Unlock();
          }
          contiguous->Release();
        }
        out.pSample->Release();
      }
      if (!loop)
        return {};
    }
  }

  // 异步 MFT 事件泵(非阻塞):NeedInput 记额度,
  // HaveOutput 取一帧。返回错误原因或空串。
  QString pumpEvents(QByteArray *annexB, bool *keyframe) {
    if (eventGen == nullptr)
      return {};
    for (;;) {
      IMFMediaEvent *event = nullptr;
      const HRESULT hr =
          eventGen->GetEvent(MF_EVENT_FLAG_NO_WAIT, &event);
      if (FAILED(hr) || event == nullptr)
        return {}; // MF_E_NO_EVENTS_AVAILABLE 等:本轮无事件
      MediaEventType type = MEUnknown;
      event->GetType(&type);
      event->Release();
      if (type == METransformNeedInput) {
        ++needInputCredits;
      } else if (type == METransformHaveOutput) {
        const QString error = drainOne(annexB, keyframe, false);
        if (!error.isEmpty())
          return error;
      }
      // METransformDrainComplete/MEError 等忽略:错误最终
      // 会以 ProcessInput/Output 失败形式暴露给调用方回退。
    }
  }
};

MfH264Encoder::MfH264Encoder() : impl_(new Impl) {}

MfH264Encoder::~MfH264Encoder() {
  stop();
  delete impl_;
}

QString MfH264Encoder::start(int width, int height, int fps,
                             int bitrateBps) {
  if (width < 16 || height < 16 || (width & 1) != 0 ||
      (height & 1) != 0)
    return QStringLiteral("MF H264 编码尺寸无效:%1x%2(须偶数)")
        .arg(width)
        .arg(height);
  if (running_ && impl_->width == width && impl_->height == height)
    return {};
  stop();
  impl_->width = width;
  impl_->height = height;
  impl_->fps = fps > 0 ? qBound(1, fps, 60) : 15;
  impl_->bitrateBps =
      bitrateBps > 0
          ? bitrateBps
          : qBound(500000,
                   static_cast<int>(static_cast<qint64>(width) *
                                    height * impl_->fps * 0.18),
                   8000000);
  impl_->timestamp100ns = 0;
  impl_->frameCount = 0;
  impl_->forceKeyframeNext = true;

  HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  impl_->comStarted = SUCCEEDED(hr);
  hr = mfStartupGuarded();
  if (FAILED(hr)) {
    stop();
    return hrText(
        "MFStartup(系统可能未装 Media Foundation:"
        "Server 需 Server-Media-Foundation 角色功能,"
        "N 版需 Media Feature Pack)",
        hr);
  }
  impl_->mfStarted = true;

  QStringList failures;

  // ---- 1) 硬件编码 MFT(MFTEnumEx,异步优先由系统排序) ----
  MFT_REGISTER_TYPE_INFO inputInfo{MFMediaType_Video,
                                  MFVideoFormat_NV12};
  MFT_REGISTER_TYPE_INFO outputInfo{MFMediaType_Video,
                                   MFVideoFormat_H264};
  IMFActivate **activates = nullptr;
  UINT32 activateCount = 0;
  hr = MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER,
                 MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT |
                     MFT_ENUM_FLAG_SORTANDFILTER,
                 &inputInfo, &outputInfo, &activates, &activateCount);
  if (SUCCEEDED(hr) && activates != nullptr) {
    for (UINT32 i = 0; i < activateCount && !running_; ++i) {
      IMFActivate *activate = activates[i];
      if (activate == nullptr)
        continue;
      WCHAR nameBuf[256] = {};
      UINT32 nameLen = 0;
      QString name = QStringLiteral("硬件 H264 编码 MFT");
      if (SUCCEEDED(activate->GetString(
              MFT_FRIENDLY_NAME_Attribute, nameBuf,
              static_cast<UINT32>(sizeof(nameBuf) / sizeof(WCHAR)),
              &nameLen)) &&
          nameBuf[0] != L'\0')
        name = QString::fromWCharArray(nameBuf);
      IMFTransform *transform = nullptr;
      const HRESULT actHr = activate->ActivateObject(
          IID_IMFTransform,
          reinterpret_cast<void **>(&transform));
      if (FAILED(actHr) || transform == nullptr) {
        failures << QStringLiteral("%1 激活失败:HRESULT 0x%2")
                        .arg(name)
                        .arg(static_cast<quint32>(actHr), 8, 16,
                             QLatin1Char('0'));
        continue;
      }
      impl_->transform = transform;
      impl_->activate = activate;
      activates[i] = nullptr; // 所有权转入 impl_
      const QString error = impl_->configure();
      if (error.isEmpty()) {
        backendName_ = name + QStringLiteral("(硬件)");
        hardware_ = true;
        running_ = true;
      } else {
        failures << QStringLiteral("%1:%2").arg(name, error);
        impl_->releaseTransform();
      }
    }
    for (UINT32 i = 0; i < activateCount; ++i) {
      if (activates[i] != nullptr)
        activates[i]->Release();
    }
    CoTaskMemFree(activates);
  } else if (FAILED(hr)) {
    failures << hrText("MFTEnumEx(硬件 H264 编码器)", hr);
  }
  if (running_)
    return {};

  // ---- 2) 系统 CMS H264 编码 MFT(同步软件编码兜底) ----
  hr = CoCreateInstance(CLSID_CMSH264EncoderMFT, nullptr,
                        CLSCTX_INPROC_SERVER, IID_IMFTransform,
                        reinterpret_cast<void **>(&impl_->transform));
  if (SUCCEEDED(hr) && impl_->transform != nullptr) {
    const QString error = impl_->configure();
    if (error.isEmpty()) {
      backendName_ =
          QStringLiteral("CMSH264EncoderMFT(软件)");
      hardware_ = false;
      running_ = true;
      return {};
    }
    failures << QStringLiteral("CMSH264EncoderMFT:%1").arg(error);
    impl_->releaseTransform();
  } else {
    failures << hrText(
        "创建 H264 Encoder MFT(CLSID_CMSH264EncoderMFT)", hr);
  }
  stop();
  return QStringLiteral("MF H264 编码器不可用:%1")
      .arg(failures.join(QStringLiteral("; ")));
}

QString MfH264Encoder::encodeI420(const QByteArray &i420, int width,
                                  int height, int durationMs,
                                  QByteArray *annexB, bool *keyframe) {
  if (annexB != nullptr)
    *annexB = QByteArray();
  if (keyframe != nullptr)
    *keyframe = false;
  if (annexB == nullptr)
    return QStringLiteral("MF H264 编码输出参数为空");
  if (!running_ || impl_->transform == nullptr) {
    const QString error =
        start(width, height, impl_->fps, impl_->bitrateBps);
    if (!error.isEmpty())
      return error;
  } else if (width != impl_->width || height != impl_->height) {
    // 尺寸变化(画质切换/窗口缩放):以新尺寸重启,
    // 首帧强制关键帧,对端 SPS 变更自动重协商。
    const int fps = impl_->fps;
    const int bitrate = impl_->bitrateBps;
    stop();
    const QString error = start(width, height, fps, bitrate);
    if (!error.isEmpty())
      return error;
  }
  const QByteArray nv12 = i420ToNv12(i420, width, height);
  if (nv12.isEmpty())
    return QStringLiteral("I420 帧数据不足:%1 字节(%2x%3)")
        .arg(i420.size())
        .arg(width)
        .arg(height);
  ++impl_->frameCount;
  // 周期关键帧(约 4 秒):对端中途加入/丢帧后可恢复,
  // 不依赖 RTCP PLI(契约未定义)。
  if (impl_->frameCount % qMax(30, impl_->fps * 4) == 0)
    impl_->forceKeyframeNext = true;

  if (impl_->async) {
    QString error = impl_->pumpEvents(annexB, keyframe);
    if (!error.isEmpty())
      return error;
    // 只保留最新帧:异步编码跟不上采集时丢旧帧保实时。
    impl_->pendingNv12 = nv12;
    impl_->pendingDurationMs = durationMs;
    if (impl_->needInputCredits > 0) {
      --impl_->needInputCredits;
      const HRESULT hr =
          impl_->submitNv12(impl_->pendingNv12,
                            impl_->pendingDurationMs);
      impl_->pendingNv12.clear();
      if (FAILED(hr) && hr != MF_E_NOTACCEPTING)
        return hrText("MF 编码 ProcessInput(异步)", hr);
    }
    error = impl_->pumpEvents(annexB, keyframe);
    if (!error.isEmpty())
      return error;
    return {};
  }

  HRESULT hr = impl_->submitNv12(nv12, durationMs);
  if (hr == MF_E_NOTACCEPTING) {
    // 输入队列满:先排空输出再重试一次,不堆延迟。
    const QString error = impl_->drainOne(annexB, keyframe, true);
    if (!error.isEmpty())
      return error;
    hr = impl_->submitNv12(nv12, durationMs);
  }
  if (FAILED(hr))
    return hrText("MF 编码 ProcessInput", hr);
  return impl_->drainOne(annexB, keyframe, true);
}

void MfH264Encoder::requestKeyframe() {
  impl_->forceKeyframeNext = true;
}

void MfH264Encoder::stop() {
  impl_->releaseTransform();
  if (impl_->mfStarted) {
    MFShutdown();
    impl_->mfStarted = false;
  }
  if (impl_->comStarted) {
    CoUninitialize();
    impl_->comStarted = false;
  }
  running_ = false;
  hardware_ = false;
  backendName_.clear();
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

struct MfH264Encoder::Impl {};
MfH264Encoder::MfH264Encoder() : impl_(new Impl) {}
MfH264Encoder::~MfH264Encoder() { delete impl_; }
QString MfH264Encoder::start(int, int, int, int) {
  return QStringLiteral("本平台无 Media Foundation H264 编码器");
}
QString MfH264Encoder::encodeI420(const QByteArray &, int, int, int,
                                  QByteArray *annexB, bool *keyframe) {
  if (annexB != nullptr)
    *annexB = QByteArray();
  if (keyframe != nullptr)
    *keyframe = false;
  return QStringLiteral("本平台无 Media Foundation H264 编码器");
}
void MfH264Encoder::requestKeyframe() {}
void MfH264Encoder::stop() {
  running_ = false;
  hardware_ = false;
  backendName_.clear();
}

#endif
