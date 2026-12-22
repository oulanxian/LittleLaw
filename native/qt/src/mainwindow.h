#pragma once
#include <QHash>
#include <functional>
#include <QJsonObject>
#include <QPair>
#include <QMainWindow>
#include <QVector>

#include "demo.h"
#include "engine.h"
#include "media.h"
#include "webrtc_sessions.h"
#include "widgets.h"

class QLabel;
class QTimer;
class QDialog;
class QScrollArea;
class QSystemTrayIcon;
class QLineEdit;
class QPushButton;
class QStackedWidget;
class QVBoxLayout;

// 桌面壳主窗口。默认真数据:构造时 loadData() 从 llcore 拉
// peers/conversationSummaries/listFileMessages/pendingRequests 填充各页;
// demoMode(--demo)才用 demo.h 的演示数据;内核未连接时为空状态 +
// 明确失败原因,不以演示数据降级冒充。
class MainWindow : public QMainWindow {
  Q_OBJECT
public:
  MainWindow(Engine *engine, const QString &engineError, bool demoMode,
             QWidget *parent = nullptr);
  void showPage(int index);
  int pageCount() const { return 6; }
  // 重新从内核拉数据并重建六页(保留当前页与皮肤)。
  void refreshAll();
  // 开发自测:--selftest-send 用,等价于在消息页输入并点发送。
  bool selftestSend(const QString &text);
  // 开发自测:等价于附件按钮选文件后发送(选首个可用会话)。
  bool selftestSendFile(const QString &path);
  // 开发自测:等价于设置页保存中转 URL(校验+持久化+重启)。
  bool selftestRendezvous(const QString &url);
  // 开发自测:等价于协助页点某设备「申请协助」。
  bool selftestRemoteRequest(const QString &deviceName);
  void saveDemoInvite(const QString &path);
  void saveDemoSharing(const QString &path);
  // 开发自测:自动同意配对请求 / 发现到指定名字设备即发起配对。
  void setAutoAcceptPair(bool on) { autoAcceptPair_ = on; }
  void setSelftestPairName(const QString &name) { selftestPairName_ = name; }

private:
  QWidget *buildNav();
  QWidget *buildWorkbench();
  QWidget *buildDevices();
  QWidget *buildMessages();
  QWidget *buildFiles();
  void openAssistForPeer(const QString &id);
  QWidget *buildAssist();
  QWidget *buildSettings();

  void loadData();
  void loadDemoData();
  void loadRealData();
  void refreshDeviceDetail();
  void refreshChat();
  void refreshFileDetail();
  void applySkin(int index);
  void setSelectedRows(QVector<ClickableFrame *> &rows, int index);
  void updateNavBadges();
  void hint(const QString &text);
  void doSend();
  // 附件:文件选择 -> transfer.sendFile(当前会话 peer/group)。
  void pickAndSendFiles(bool imagesOnly);
  bool doSendFile(const QString &path, const QString &caption,
                  QString *error);
  // 中转 URL:校验 -> QSettings 持久化 -> 重启 transport。
  bool applyRendezvousUrl(const QString &url, QString *error);
  // 远控信令(remote.* facade;内核未暴露时如实报错进日志)。
  // 双模式:请求控制=我操作对方(remote.request,对方确认);
  // 邀请控制=分享我的屏幕邀请对方操作(消息信令通知对方发起
  // 请求控制,我在邀请弹窗确认后被控;内核无 host 主动邀请
  // 方法,不假装有)。
  void remoteRequest(Device d, bool viewOnly = false);
  void sendRemoteRequest(Device d, const QJsonObject &params);
  void remoteInviteControl(const Device &d);
  void remoteRespond(bool accept, const QString &requestKey, bool input = false,
                     bool clipboard = false, bool file = false);
  void remoteEnd();
  void remoteLog(const QString &text);
  void remoteSendInput(const QJsonObject &event);
  // 被控输入注入(DataChannel/remoteInput 共用,过权限门)。
  void injectRemoteInput(const QJsonObject &event);
  // 扫码配对对话框(粘贴/图片导入/摄像头可选/手动 IP/我的二维码)。
  void showScanPair(bool myCodeFirst);
  // 本机局域网地址 "IP:端口" 列表(多网卡列全;facade
  // pairing.localAddresses 与 QNetworkInterface 取并集)。
  QStringList localLanAddresses();
  // 通话界面(call.*:拨打/接听/拒绝/挂断/静音/摄像头/失败原因)。
  void showCallDialog(const QString &peerId, const QString &peerName);
  // 来电弹窗(事件触发 + call.state 回放兜底,非模态不阻塞轮询)。
  void showIncomingCall(const QString &peerId, bool video);
  // 被控邀请弹窗(权限勾选后 remote.respond,非模态)。
  void showRemoteInvite(const QJsonObject &event);
  // 独立远控窗口(画面拉帧/键鼠映射/工具栏/权限开关/断开)。
  void showRemoteWindow();
  // 状态回放:每轮 poll 后以 call.state/remote.state 为准补弹窗/
  // 同步会话状态,事件错过也不丢邀请。
  void syncCallRemoteState();
  // 图片/视频全屏预览(缩放/滑动/播放;右上角感叹号看参数)。
  void showMediaPreview(const QVector<MediaItem> &items, int index);
  // 转发:选目标会话/设备后文本 sendText、文件 sendFile。
  void showForwardPicker(const QString &title,
                         const std::function<void(const Conversation &)>
                             &onPick);
  void forwardText(const QString &text);
  void forwardFile(const QString &path, const QString &caption);
  // 旧 .llenc 一键解密导出(保存对话框选明文原名位置)。
  void decryptExportFile(const QString &encPath,
                         const QString &originalName);
  // 定位并打开某设备的私聊会话;不存在返回 false。
  bool openConversationForPeer(const QString &peerId);
  void syncClipboardToPeer(const Device &d);
  void notifyDesktop(const QString &title, const QString &text,
                     const QString &prefKey);
  bool notifEnabled(const QString &key, bool fallback) const;
  bool eventFilter(QObject *watched, QEvent *event) override;
  void pollEvents(); // 1s 轮询 engine.pollEvents,有相关事件才刷新
  QString peerName(const QString &deviceId) const;
  bool realMode() const { return !demoMode_ && engine_->isOpen(); }

  Engine *engine_;
  QString engineError_;
  bool demoMode_ = false;
  WashBackground *bg_ = nullptr;
  QStackedWidget *pages_ = nullptr;
  QVector<QPushButton *> navButtons_;
  QStringList navLabels_;
  QLabel *statusHint_ = nullptr;
  int skinIndex_ = 0;

  // 数据(真数据或 --demo 演示数据,形状一致)
  QVector<Device> devices_;
  QVector<Conversation> conversations_;
  QVector<Transfer> transfers_;
  QVector<PendingPairing> pendingPairings_;
  QVector<Discovered> discovered_;
  QString myId_, myName_;
  qint64 fileStatsCount_ = 0, fileStatsBytes_ = 0;
  int totalUnread_ = 0;
  int discoveredCount_ = 0; // discovery.current 未配对发现数
  bool autoAcceptPair_ = false;
  QString selftestPairName_;
  bool selftestPairStarted_ = false;
  QString loadError_;       // 真数据拉取失败原因(逐项拼接)

  int selDevice_ = 0;
  int selConversation_ = 0;
  int selTransfer_ = 0;

  QVector<ClickableFrame *> deviceRows_, convRows_, fileRows_;
  QVBoxLayout *deviceDetail_ = nullptr;
  QVBoxLayout *chatLayout_ = nullptr;
  QLabel *chatTitle_ = nullptr;
  QLabel *chatRouteChip_ = nullptr;
  QLineEdit *chatInput_ = nullptr;
  QPushButton *sendBtn_ = nullptr;
  QVBoxLayout *fileDetail_ = nullptr;
  QVector<ToggleSwitch *> toggles_;
  QVector<ClickableFrame *> skinTiles_; // 设置页皮肤磁贴(选中环)
  QLineEdit *rendezvousInput_ = nullptr;

  // 远控会话状态(跨 refreshAll 保留;信令走 remote.* facade)
  enum class RemoteState { Idle, Requesting, Incoming, Active };
  RemoteState remoteState_ = RemoteState::Idle;
  QString remotePeerId_, remotePeerName_;
  // 邀请控制已发出、等对方发起请求控制的对端(空=无)。
  QString inviteAwaitingPeerId_, inviteAwaitingPeerName_;
  QStringList remoteLog_;
  // 公网临时协助(remote.publicInfo 的 public 对象;空=未开启)
  QJsonObject publicRemote_;
  QJsonObject trustedAccess_;
  bool trustedLoadFailed_ = false;
  void loadTrustedAccess();
  void configureTrustedAccess(Device device);
  void revokeTrustedAccess();
  QString publicCode_; // 本次签发的一次性验证码(仅内存展示)
  QSystemTrayIcon *tray_ = nullptr;
  bool assistPermsExpanded_ = false;
  bool assistTemporaryExpanded_ = false;
  bool assistLogExpanded_ = false;
  QString assistTargetId_; // 协助页预选目标(设备详情/聊天跳转)
  QScrollArea *settingsScroll_ = nullptr;
  QVector<QWidget *> settingsCards_;
  bool permInput_ = false, permClipboard_ = false, permFile_ = false;
  bool remoteInputErrorLogged_ = false;
  // 传输进度 fileId -> (doneBytes,totalBytes);progress/
  // serveFinished/receiveFinished 事件维护,终态置 100%。
  QHash<QString, QPair<qint64, qint64>> transferProgress_;
  // 会话已授予权限(remote.state session.permissions)。
  bool grantedInput_ = false, grantedClipboard_ = false,
       grantedFile_ = false;
  QString remoteRole_; // host/controller
  // 非模态弹窗/窗口(防重复打开;关闭后置空)。
  // 真实媒体采集:被控截屏 WebRTC 上行 / 通话音视频。
  ScreenCapture *screenCapture_ = nullptr;
  // WebRTC 会话总控(远控/通话 PC;远控失败明确诊断)。
  WebRtcSessions *webrtc_ = nullptr;
  QPixmap webrtcRemoteFrame_; // 主控 WebRTC 最新画面
  qint64 webrtcRemoteFrameAtMs_ = 0;
  bool captureBad_ = false; // 采集好/坏翻转提示去重
  CallMedia *callMedia_ = nullptr;
  QPixmap remoteVideoFrame_; // 对端视频最新帧(通话窗显示)
  QTimer *pollTimer_ = nullptr;
  int pollRounds_ = 0;
  QDialog *incomingCallDialog_ = nullptr;
  QDialog *remoteInviteDialog_ = nullptr;
  QDialog *callDialog_ = nullptr;
  QDialog *remoteWindow_ = nullptr;
  QString incomingCallPeerId_;
  QString remoteInvitePeerId_;
  QString remoteRequestKey_;
  QString lastNotification_;
  qint64 lastNotificationMs_ = 0;
  QTimer *hintTimer_ = nullptr;
};
