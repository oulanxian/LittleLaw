#pragma once
// llcore 门面引擎的 QObject 包装:壳只绑这一对句柄(engine_create/call/close),
// JSON 命令分发,方法表见 native/llcore/include/llcore.h 阶段 5 一节。
#include <QJsonObject>
#include <QObject>
#include <QString>
#include <QStringList>
#include <QByteArray>

struct llcore_engine;

class Engine : public QObject {
  Q_OBJECT
public:
  explicit Engine(QObject *parent = nullptr);
  ~Engine() override;

  // transport 真启动选项:TLS/gRPC 服务端 + UDP 发现。
  struct TransportOptions {
    int grpcPort = 47520;
    int discoveryPort = 47521;
    QStringList discoveryTargets; // "host:port" 手动目标(同机测试)
    QString rendezvousUrl;        // ws(s):// 中转;空=不连中转
    // 文件保险库:默认关,接收文件明文原名落盘可直接打开;
    // 只有用户显式开启才加密为 .llenc。
    bool encryptFilesAtRest = false;
  };

  // dataDir 下加载或创建 identity 三文件 + littlelaw.db,并以
  // transport 模式真启动内核节点(设备真在线、消息真投递)。
  // 失败返回 false,error 带错误码与原因,壳据此优雅降级。
  bool open(const QString &dataDir, const QString &deviceName,
            const QString &deviceModel, QString *error,
            const TransportOptions &transport);
  bool isOpen() const { return handle_ != nullptr; }
  quint32 abiVersion() const;
  QString rendezvousUrl() const { return transport_.rendezvousUrl; }
  // 换中转 URL 并重启 transport:关旧引擎句柄(停真节点)后以
  // 同 dataDir/端口重开。失败返回 false 且句柄为空(壳显示
  // 未连接 + 原因),已持久化的新 URL 下次启动仍生效。
  bool reopenWithRendezvous(const QString &url, QString *error);
  QString dataDir() const { return dataDir_; }
  // 备份/恢复用:停引擎(释放 DB/identity 文件)后以原参数重开。
  void close();
  bool reopen(QString *error);

  // ---- OOB 配对引导码 / QR 分片 / 备份加解密(C ABI 直绑) ----
  // 失败返回空并填 error(带错误码);qrParseFrame 非分片帧返回
  // 空对象且 error 为空(表示整码,非错误)。
  QString oobEncode(const QJsonObject &payload, QString *error);
  QJsonObject oobDecode(const QString &blob, QString *error);
  QStringList qrSplit(const QString &blob, QString *error);
  QJsonObject qrParseFrame(const QString &text, QString *error);
  QString qrReassemble(const QStringList &frames, QString *error);
  QByteArray backupEncrypt(const QString &passphrase,
                           const QByteArray &plaintext, QString *error);
  QByteArray backupDecrypt(const QString &passphrase,
                           const QByteArray &packed, QString *error);
  // 旧保险库文件(.llenc)一键解密导出为明文原名
  // (llcore_vault_key_open + llcore_vault_decrypt_file)。
  bool vaultDecryptFile(const QString &encPath, const QString &outPath,
                        QString *error);

  // 通用 JSON 分发:{"method": method, ...fields} -> outcome 对象。
  // 失败返回空对象并填 error。探长重试约定(逐字节相同 request)在此封装。
  QJsonObject call(const QString &method, const QJsonObject &fields = {},
                   QString *error = nullptr);

  // ---- 媒体帧上行(内核自动投递,壳只喂已编码帧) ----
  // 被控截屏 JPEG -> remote.sendMediaFrame{codec:"jpeg",
  // keyframe,sequence,width,height,payloadBase64};主控经
  // remote.frameLatest 取 jpeg。返回空串=已真投递到对端
  // (outcome.delivered=true),否则 droppedReason/未投递原因。
  // 只看 sent 会假成功:帧进了内核但直连/中转都送不出去时
  // sent=true 而 delivered=false,界面曾报「共享中」却无画面。
  // transportOut 非空时回填投递通道 direct/relay/undelivered。
  QString remoteSendMediaFrame(const QByteArray &jpeg, int width,
                               int height, qint64 sequence,
                               QString *transportOut = nullptr);
  // 通话帧 -> call.sendMediaFrame{kind,codec,payloadBase64}
  // (音频 pcm16 16k 单声道,视频 jpeg);对端收
  // callMediaFrame 事件。返回空串=已真投递,否则原因
  // (muted/cameraOff/notInCall/undelivered 等)。
  QString callSendMediaFrame(const QString &kind, const QString &codec,
                             const QByteArray &payload, int width = 0,
                             int height = 0);
  // ---- WebRTC 真媒体轨信令(remote_webrtc 载体) ----
  // 壳的 PeerConnection(桌面 llwebrtc/平台栈)产出的本地
  // SDP/candidate 经此回注内核,内核绑活动会话后走已认证
  // 直连/中转投递;对端 remoteWebRtcOffer/Answer/Ice 事件
  // 在 pollEvents 里喂 PC。被控发 offer、主控 answer。
  // 返回空串=已入队投递,否则内核拒绝原因(无活动会话/
  // 角色不符等)。PC 本体在 WebRtcSessions(llwebrtc),
  // 8 秒未连通回退 JPEG 帧通道。
  QString remoteWebRtcOffer(const QString &sdp);
  QString remoteWebRtcAnswer(const QString &sdp);
  QString remoteWebRtcIce(const QString &candidate, const QString &sdpMid,
                          int sdpMLineIndex);
  QString remoteWebRtcIceComplete();
  QString remoteWebRtcBye(const QString &reason);

  // engine.info 缓存(deviceId/deviceName/fingerprint/...)。
  QJsonObject info() const { return info_; }
  // 重新拉 engine.info(在线列表/实际端口会变)并更新缓存。
  QJsonObject refreshInfo();

private:
  llcore_engine *handle_ = nullptr;
  QJsonObject info_;
  // reopen 复用的启动参数(open 时记录)。
  QString dataDir_, deviceName_, deviceModel_;
  TransportOptions transport_;
};
