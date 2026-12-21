#include "engine.h"

#include <QDateTime>
#include <QDir>
#include <cstring>
#include <QJsonArray>
#include <QJsonArray>
#include <QJsonDocument>

#include "llcore.h"

namespace {
QString errText(int rc) {
  switch (rc) {
  case LLCORE_ERR_ARG: return QStringLiteral("参数无效");
  case LLCORE_ERR_AUTH: return QStringLiteral("认证失败");
  case LLCORE_ERR_IO: return QStringLiteral("IO/随机源失败");
  case LLCORE_ERR_KEY: return QStringLiteral("密钥无效");
  case LLCORE_ERR_FORMAT: return QStringLiteral("格式无效");
  case LLCORE_ERR_BUFFER: return QStringLiteral("输出缓冲不足");
  case LLCORE_ERR_STORE: return QStringLiteral("store 数据库错误");
  default: return QStringLiteral("未知错误");
  }
}

// 错误码只是粗分类(-3 同时覆盖建目录/写身份/随机源):失败后
// 立即取内核明细(操作/路径/OS 错误号)拼进报错,不再只报 -3。
QString errDetail(int rc) {
  size_t need = 0;
  llcore_last_error_message(nullptr, 0, &need);
  if (need == 0)
    return errText(rc);
  QByteArray buf(static_cast<qsizetype>(need), Qt::Uninitialized);
  size_t len = 0;
  if (llcore_last_error_message(
          reinterpret_cast<uint8_t *>(buf.data()),
          static_cast<size_t>(buf.size()), &len) != LLCORE_OK)
    return errText(rc);
  buf.resize(static_cast<qsizetype>(len));
  return QStringLiteral("%1:%2").arg(errText(rc), QString::fromUtf8(buf));
}
} // namespace

Engine::Engine(QObject *parent) : QObject(parent) {}

Engine::~Engine() {
  if (handle_)
    llcore_engine_close(handle_);
}

quint32 Engine::abiVersion() const { return llcore_abi_version(); }

bool Engine::open(const QString &dataDir, const QString &deviceName,
                  const QString &deviceModel, QString *error,
                  const TransportOptions &transport) {
  // 数据目录建不出来先在这里报清路径,不要把空/坏路径丢给内核
  // 换一个无上下文的 -3(QStandardPaths 在 Windows 上若
  // AppDataLocation 取不到会返回空串)。
  if (dataDir.isEmpty() || !QDir().mkpath(dataDir)) {
    if (error)
      *error = QStringLiteral("数据目录无法创建:%1")
                   .arg(dataDir.isEmpty() ? QStringLiteral("(空路径)")
                                          : dataDir);
    return false;
  }
  dataDir_ = dataDir;
  deviceName_ = deviceName;
  deviceModel_ = deviceModel;
  transport_ = transport;
  QJsonArray targets;
  for (const QString &t : transport.discoveryTargets)
    targets.append(t);
  QJsonObject transportObj{{"enabled", true},
                           {"grpcPort", transport.grpcPort},
                           {"discoveryPort", transport.discoveryPort},
                           {"discoveryEnabled", true},
                           {"discoveryTargets", targets},
                           {"announceIntervalMs", 3000},
                           {"autoAcceptFiles", true},
                           // 显式写出:默认明文原名落盘。
                           {"encryptFilesAtRest",
                            transport.encryptFilesAtRest}};
  if (!transport.rendezvousUrl.isEmpty())
    transportObj.insert(QStringLiteral("rendezvousUrl"),
                        transport.rendezvousUrl);
  QJsonObject config{
      {"dataDir", dataDir},
      {"deviceName", deviceName},
      {"deviceModel", deviceModel},
#if defined(Q_OS_WIN)
      {"platform", QStringLiteral("windows-qt")},
#elif defined(Q_OS_MACOS)
      {"platform", QStringLiteral("macos-qt")},
#else
      {"platform", QStringLiteral("linux-qt")},
#endif
      {"useVault", transport.encryptFilesAtRest},
      {"transport", transportObj},
  };
  const QByteArray bytes =
      QJsonDocument(config).toJson(QJsonDocument::Compact);
  const int rc = llcore_engine_create(
      reinterpret_cast<const uint8_t *>(bytes.constData()),
      static_cast<size_t>(bytes.size()), &handle_);
  if (rc != LLCORE_OK || !handle_) {
    handle_ = nullptr;
    if (error)
      *error = QStringLiteral("llcore_engine_create 失败(%1:%2),dataDir=%3")
                   .arg(rc)
                   .arg(errDetail(rc), dataDir);
    return false;
  }
  QString infoErr;
  info_ = call(QStringLiteral("engine.info"), {}, &infoErr);
  if (info_.isEmpty() && error)
    *error = infoErr;
  return true;
}

bool Engine::reopenWithRendezvous(const QString &url, QString *error) {
  if (dataDir_.isEmpty()) {
    if (error)
      *error = QStringLiteral("引擎从未成功打开,无法重启 transport");
    return false;
  }
  if (handle_) {
    llcore_engine_close(handle_); // 停真节点:发现/会话/中转一并停
    handle_ = nullptr;
  }
  info_ = {};
  TransportOptions next = transport_;
  next.rendezvousUrl = url;
  return open(dataDir_, deviceName_, deviceModel_, error, next);
}

QJsonObject Engine::call(const QString &method, const QJsonObject &fields,
                         QString *error) {
  if (!handle_) {
    if (error)
      *error = QStringLiteral("内核未连接");
    return {};
  }
  QJsonObject request = fields;
  request.insert(QStringLiteral("method"), method);
  const QByteArray bytes =
      QJsonDocument(request).toJson(QJsonDocument::Compact);
  const auto *reqPtr =
      reinterpret_cast<const uint8_t *>(bytes.constData());
  const size_t reqLen = static_cast<size_t>(bytes.size());

  QByteArray out(64 * 1024, Qt::Uninitialized);
  size_t outLen = 0;
  int rc = llcore_engine_call(handle_, reqPtr, reqLen,
                              reinterpret_cast<uint8_t *>(out.data()),
                              static_cast<size_t>(out.size()), &outLen);
  if (rc == LLCORE_ERR_BUFFER) {
    // 探长重试:逐字节相同的 request 连续重试只回放缓存,副作用不重复执行。
    out.resize(static_cast<qsizetype>(outLen));
    rc = llcore_engine_call(handle_, reqPtr, reqLen,
                            reinterpret_cast<uint8_t *>(out.data()),
                            static_cast<size_t>(out.size()), &outLen);
  }
  if (rc != LLCORE_OK) {
    if (error)
      *error = QStringLiteral("%1 失败(%2:%3)")
                   .arg(method)
                   .arg(rc)
                   .arg(errDetail(rc));
    return {};
  }
  out.resize(static_cast<qsizetype>(outLen));
  const QJsonDocument doc = QJsonDocument::fromJson(out);
  if (doc.isNull()) {
    if (error)
      *error = QStringLiteral("%1 返回非 JSON").arg(method);
    return {};
  }
  // 门面新模块 outcome 为对象;store./sync. 转发为原始结果(可为数组/标量),
  // 统一包一层 {"result": ...} 供调用方取。
  if (doc.isObject())
    return doc.object();
  if (doc.isArray())
    return QJsonObject{{"result", doc.array()}};
  return QJsonObject{{"result", QJsonValue::fromVariant(doc.toVariant())}};
}

void Engine::close() {
  if (handle_) {
    llcore_engine_close(handle_);
    handle_ = nullptr;
  }
  info_ = {};
}

bool Engine::reopen(QString *error) {
  if (dataDir_.isEmpty()) {
    if (error)
      *error = QStringLiteral("引擎从未成功打开,无法重启");
    return false;
  }
  close();
  return open(dataDir_, deviceName_, deviceModel_, error, transport_);
}

namespace {
// 变长输出 C ABI 通用调用:缓冲不足按 out_len 扩容重试(上限 256MiB)。
using VarFn = int (*)(const uint8_t *, size_t, uint8_t *, size_t, size_t *);
QByteArray callVariable(VarFn fn, const QByteArray &input, const char *name,
                        QString *error, int *rcOut = nullptr) {
  QByteArray out(64 * 1024, Qt::Uninitialized);
  for (int attempt = 0; attempt < 4; ++attempt) {
    size_t outLen = 0;
    const int rc = fn(reinterpret_cast<const uint8_t *>(input.constData()),
                      static_cast<size_t>(input.size()),
                      reinterpret_cast<uint8_t *>(out.data()),
                      static_cast<size_t>(out.size()), &outLen);
    if (rcOut)
      *rcOut = rc;
    if (rc == LLCORE_OK) {
      out.resize(static_cast<qsizetype>(outLen));
      return out;
    }
    if (rc == LLCORE_ERR_BUFFER && outLen > static_cast<size_t>(out.size()) &&
        outLen <= 256u * 1024 * 1024) {
      out.resize(static_cast<qsizetype>(outLen));
      continue;
    }
    if (error)
      *error = QStringLiteral("%1 失败(%2:%3)")
                   .arg(QString::fromLatin1(name))
                   .arg(rc)
                   .arg(errText(rc));
    return {};
  }
  if (error)
    *error = QStringLiteral("%1 输出持续增长,已放弃").arg(name);
  return {};
}
} // namespace

QString Engine::oobEncode(const QJsonObject &payload, QString *error) {
  const QByteArray json = QJsonDocument(payload).toJson(QJsonDocument::Compact);
  return QString::fromUtf8(
      callVariable(llcore_oob_encode, json, "llcore_oob_encode", error));
}

QJsonObject Engine::oobDecode(const QString &blob, QString *error) {
  const QByteArray json = callVariable(llcore_oob_decode, blob.toUtf8(),
                                       "llcore_oob_decode", error);
  if (json.isEmpty())
    return {};
  return QJsonDocument::fromJson(json).object();
}

QStringList Engine::qrSplit(const QString &blob, QString *error) {
  QByteArray out(64 * 1024, Qt::Uninitialized);
  for (int attempt = 0; attempt < 4; ++attempt) {
    size_t outLen = 0;
    const QByteArray input = blob.toUtf8();
    const int rc = llcore_qr_split(
        reinterpret_cast<const uint8_t *>(input.constData()),
        static_cast<size_t>(input.size()), 0,
        reinterpret_cast<uint8_t *>(out.data()),
        static_cast<size_t>(out.size()), &outLen);
    if (rc == LLCORE_OK) {
      out.resize(static_cast<qsizetype>(outLen));
      QStringList frames;
      for (const QJsonValue &v : QJsonDocument::fromJson(out).array())
        frames.push_back(v.toString());
      return frames;
    }
    if (rc == LLCORE_ERR_BUFFER && outLen > static_cast<size_t>(out.size())) {
      out.resize(static_cast<qsizetype>(outLen));
      continue;
    }
    if (error)
      *error = QStringLiteral("llcore_qr_split 失败(%1:%2)")
                   .arg(rc)
                   .arg(errText(rc));
    return {};
  }
  return {};
}

QJsonObject Engine::qrParseFrame(const QString &text, QString *error) {
  int rc = LLCORE_OK;
  const QByteArray json = callVariable(llcore_qr_parse_frame, text.toUtf8(),
                                       "llcore_qr_parse_frame", error, &rc);
  if (rc == LLCORE_ERR_FORMAT) {
    if (error)
      error->clear(); // 非分片帧 = 整码,不是错误
    return {};
  }
  if (json.isEmpty())
    return {};
  return QJsonDocument::fromJson(json).object();
}

QString Engine::qrReassemble(const QStringList &frames, QString *error) {
  QJsonArray array;
  for (const QString &f : frames)
    array.append(f);
  const QByteArray json =
      QJsonDocument(array).toJson(QJsonDocument::Compact);
  return QString::fromUtf8(
      callVariable(llcore_qr_reassemble, json, "llcore_qr_reassemble", error));
}

namespace {
using BackupFn = int (*)(const uint8_t *, size_t, const uint8_t *, size_t,
                         uint8_t *, size_t, size_t *);
QByteArray callBackup(BackupFn fn, const QString &passphrase,
                      const QByteArray &input, const char *name,
                      QString *error) {
  const QByteArray pass = passphrase.toUtf8();
  QByteArray out(input.size() + 64 * 1024, Qt::Uninitialized);
  for (int attempt = 0; attempt < 4; ++attempt) {
    size_t outLen = 0;
    const int rc = fn(reinterpret_cast<const uint8_t *>(pass.constData()),
                      static_cast<size_t>(pass.size()),
                      reinterpret_cast<const uint8_t *>(input.constData()),
                      static_cast<size_t>(input.size()),
                      reinterpret_cast<uint8_t *>(out.data()),
                      static_cast<size_t>(out.size()), &outLen);
    if (rc == LLCORE_OK) {
      out.resize(static_cast<qsizetype>(outLen));
      return out;
    }
    if (rc == LLCORE_ERR_BUFFER && outLen > static_cast<size_t>(out.size()) &&
        outLen <= 256u * 1024 * 1024) {
      out.resize(static_cast<qsizetype>(outLen));
      continue;
    }
    if (error)
      *error = QStringLiteral("%1 失败(%2:%3,口令错误也会报格式/认证错误)")
                   .arg(QString::fromLatin1(name))
                   .arg(rc)
                   .arg(errText(rc));
    return {};
  }
  return {};
}
} // namespace

QByteArray Engine::backupEncrypt(const QString &passphrase,
                                 const QByteArray &plaintext, QString *error) {
  return callBackup(llcore_backup_encrypt, passphrase, plaintext,
                    "llcore_backup_encrypt", error);
}

QByteArray Engine::backupDecrypt(const QString &passphrase,
                                 const QByteArray &packed, QString *error) {
  return callBackup(llcore_backup_decrypt, passphrase, packed,
                    "llcore_backup_decrypt", error);
}

bool Engine::vaultDecryptFile(const QString &encPath,
                              const QString &outPath, QString *error) {
  const QByteArray dir = dataDir_.toUtf8();
  const QByteArray enc = encPath.toUtf8();
  const QByteArray out = outPath.toUtf8();
  uint8_t key[32];
  int rc = llcore_vault_key_open(
      reinterpret_cast<const uint8_t *>(dir.constData()),
      static_cast<size_t>(dir.size()), key);
  if (rc != LLCORE_OK) {
    if (error)
      *error = QStringLiteral("打开保险库密钥失败(%1:%2)")
                   .arg(rc)
                   .arg(errText(rc));
    return false;
  }
  rc = llcore_vault_decrypt_file(
      key, reinterpret_cast<const uint8_t *>(enc.constData()),
      static_cast<size_t>(enc.size()),
      reinterpret_cast<const uint8_t *>(out.constData()),
      static_cast<size_t>(out.size()));
  // 主密钥用完即清,不留内存副本。
  std::memset(key, 0, sizeof(key));
  if (rc != LLCORE_OK) {
    if (error)
      *error = QStringLiteral("解密导出失败(%1:%2,文件可能已损坏或"
                              "不属于本机保险库)")
                   .arg(rc)
                   .arg(errText(rc));
    return false;
  }
  return true;
}

namespace {
// WebRTC 信令回注共用:空串=已入队,否则错误原因。
QString webrtcSignal(Engine *engine, const QString &method,
                     const QJsonObject &fields) {
  QString err;
  engine->call(method, fields, &err);
  return err;
}
} // namespace

QString Engine::remoteWebRtcOffer(const QString &sdp) {
  return webrtcSignal(this, QStringLiteral("remote.webrtcOffer"),
                      QJsonObject{{"sdp", sdp}});
}

QString Engine::remoteWebRtcAnswer(const QString &sdp) {
  return webrtcSignal(this, QStringLiteral("remote.webrtcAnswer"),
                      QJsonObject{{"sdp", sdp}});
}

QString Engine::remoteWebRtcIce(const QString &candidate,
                                const QString &sdpMid, int sdpMLineIndex) {
  QJsonObject fields{{"candidate", candidate}};
  if (!sdpMid.isEmpty())
    fields.insert("sdpMid", sdpMid);
  if (sdpMLineIndex >= 0)
    fields.insert("sdpMLineIndex", sdpMLineIndex);
  return webrtcSignal(this, QStringLiteral("remote.webrtcIce"), fields);
}

QString Engine::remoteWebRtcIceComplete() {
  return webrtcSignal(this, QStringLiteral("remote.webrtcIceComplete"), {});
}

QString Engine::remoteWebRtcBye(const QString &reason) {
  QJsonObject fields;
  if (!reason.isEmpty())
    fields.insert("reason", reason);
  return webrtcSignal(this, QStringLiteral("remote.webrtcBye"), fields);
}

QJsonObject Engine::refreshInfo() {
  QString err;
  const QJsonObject fresh = call(QStringLiteral("engine.info"), {}, &err);
  if (!fresh.isEmpty())
    info_ = fresh;
  return info_;
}

QString Engine::remoteSendMediaFrame(const QByteArray &jpeg, int width,
                                     int height, qint64 sequence,
                                     QString *transportOut) {
  QString err;
  const QJsonObject out = call(
      QStringLiteral("remote.sendMediaFrame"),
      QJsonObject{{"codec", QStringLiteral("jpeg")},
                  {"keyframe", true},
                  {"sequence", sequence},
                  {"width", width},
                  {"height", height},
                  {"timestampMs", QDateTime::currentMSecsSinceEpoch()},
                  {"payloadBase64",
                   QString::fromLatin1(jpeg.toBase64())}},
      &err);
  if (!err.isEmpty())
    return err;
  const QString dropped = out.value("droppedReason").toString();
  if (!dropped.isEmpty())
    return dropped;
  if (out.contains("sent") && !out.value("sent").toBool())
    return QStringLiteral("内核未接受该帧");
  // sent 只表示帧进了内核分片队列;delivered/transport 才是
  // 真投递结果(直连优先/中转兜底,见 facade_ffi
  // deliver_media_signal_live)。未投递如实报错,不报共享中。
  const QString transport = out.value("transport").toString();
  if (transportOut)
    *transportOut = transport;
  if (out.contains("delivered") && !out.value("delivered").toBool()) {
    const int fragments = out.value("fragments").toInt();
    const int deliveredFragments =
        out.value("fragmentsDelivered").toInt();
    if (transport == QStringLiteral("queued"))
      return QStringLiteral("帧已排队待投递(transport=queued,"
                            "分片 %1/%2)")
          .arg(deliveredFragments)
          .arg(fragments);
    return QStringLiteral("帧未投递到对方(transport=%1,分片 %2/%3;"
                          "对方离线、直连未通且中转未连接时如此)")
        .arg(transport.isEmpty() ? QStringLiteral("undelivered")
                                 : transport)
        .arg(deliveredFragments)
        .arg(fragments);
  }
  return {};
}

QString Engine::callSendMediaFrame(const QString &kind,
                                   const QString &codec,
                                   const QByteArray &payload, int width,
                                   int height) {
  QString err;
  const QJsonObject out = call(
      QStringLiteral("call.sendMediaFrame"),
      QJsonObject{{"kind", kind},
                  {"codec", codec},
                  {"keyframe", kind == QStringLiteral("video")},
                  {"width", width},
                  {"height", height},
                  {"timestampMs", QDateTime::currentMSecsSinceEpoch()},
                  {"payloadBase64",
                   QString::fromLatin1(payload.toBase64())}},
      &err);
  if (!err.isEmpty())
    return err;
  const QString dropped = out.value("droppedReason").toString();
  if (!dropped.isEmpty())
    return dropped;
  if (out.contains("accepted") && !out.value("accepted").toBool())
    return QStringLiteral("内核未接受该帧");
  // 与远控同口径:accepted 只表示封帧成功,delivered 才是
  // 真投递;未投递如实回原因,通话界面据此显示媒体状态。
  if (out.contains("delivered") && !out.value("delivered").toBool()) {
    const QString transport = out.value("transport").toString();
    return QStringLiteral("undelivered(transport=%1)")
        .arg(transport.isEmpty() ? QStringLiteral("undelivered")
                                 : transport);
  }
  return {};
}
