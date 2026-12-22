#include "mainwindow.h"

#include "backup.h"

#include <QApplication>
#include <QButtonGroup>
#include <QClipboard>
#include <QImageReader>
#include <QInputDialog>
#include <QMenu>
#include <QSystemTrayIcon>
#include <QDateTime>
#include <QDesktopServices>
#include <QDir>
#include <QDialog>
#include <QCheckBox>
#include <QDialogButtonBox>
#include <QFileDialog>
#include <QFileInfo>
#include <QGridLayout>
#include <QJsonArray>
#include <QJsonObject>
#include <QKeyEvent>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QMouseEvent>
#include <QWheelEvent>
#include <QProcess>
#include <QProgressBar>
#include <QTcpSocket>
#include <QUdpSocket>
#include <QPushButton>
#include <QScrollArea>
#include <QSettings>
#include <QStackedWidget>
#include <QStandardPaths>
#include <QStatusBar>
#include <QStyle>
#include <QTimer>
#include <QUrl>
#include <algorithm>
#include <functional>

namespace {

QWidget *scrollWrap(QWidget *content) {
  auto *area = new QScrollArea;
  area->setWidgetResizable(true);
  area->setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
  area->setWidget(content);
  content->setAutoFillBackground(false);
  return area;
}

QPushButton *ghostBtn(const QString &text) {
  auto *b = new QPushButton(text);
  b->setObjectName(QStringLiteral("ghost"));
  b->setCursor(Qt::PointingHandCursor);
  return b;
}
QPushButton *primaryBtn(const QString &text) {
  auto *b = new QPushButton(text);
  b->setObjectName(QStringLiteral("primary"));
  b->setCursor(Qt::PointingHandCursor);
  return b;
}

// 连接模式徽标:lan 局域网直连/p2p P2P 直连/relay 中继/
QWidget *linkChip(const Device &d) {
  const QString text = d.routeText();
  if (d.route == QStringLiteral("lan") ||
      (d.route.isEmpty() && d.link == QStringLiteral("直连")))
    return chip(text, QColor("#1e7a4c"), QColor("#e2f2e7"));
  if (d.route == QStringLiteral("p2p"))
    return chip(text, QColor("#1d5fa8"), QColor("#e1edf9"));
  if (d.route == QStringLiteral("relay") ||
      (d.route.isEmpty() && d.link == QStringLiteral("中继")))
    return chip(text, QColor("#8a6a2b"), QColor("#f5eedd"));
  return chip(text.isEmpty() ? QStringLiteral("离线") : text, pal::kMuted,
              QColor("#edf1ef"));
}

// 中列列表行:头像/图标 + 标题 + 副题 + 右侧小字
ClickableFrame *listRow(QWidget *leading, const QString &title,
                        const QString &sub, const QString &right = {},
                        int unread = 0) {
  auto *row = new ClickableFrame;
  row->setObjectName(QStringLiteral("row"));
  auto *lay = hbox(row, 0, 11);
  lay->setContentsMargins(10, 9, 10, 9);
  lay->addWidget(leading);
  auto *texts = new QVBoxLayout;
  texts->setSpacing(2);
  auto *t = label(title, 13, QFont::DemiBold);
  t->setWordWrap(false);
  t->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
  texts->addWidget(t);
  auto *s = muted(sub, 12);
  s->setWordWrap(false);
  s->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
  texts->addWidget(s);
  lay->addLayout(texts, 1);
  if (!right.isEmpty() || unread > 0) {
    auto *side = new QVBoxLayout;
    side->setSpacing(4);
    side->setAlignment(Qt::AlignRight | Qt::AlignVCenter);
    if (!right.isEmpty()) {
      auto *r = label(right, 11, QFont::Normal, pal::kFaint);
      r->setAlignment(Qt::AlignRight);
      side->addWidget(r);
    }
    if (unread > 0) {
      auto *badge = chip(QString::number(unread), Qt::white,
                         QColor("#14705f"));
      badge->setFixedWidth(22);
      side->addWidget(badge, 0, Qt::AlignRight);
    }
    lay->addLayout(side);
  }
  return row;
}

QWidget *middlePanel(const QString &title, const QString &searchHint,
                     QVBoxLayout **listOut,
                     const std::function<void(const QString &)> &onSearch =
                         nullptr) {
  auto *panel = new QFrame;
  panel->setObjectName(QStringLiteral("panel"));
  panel->setFixedWidth(308);
  auto *lay = vbox(panel, 18, 12);
  lay->addWidget(label(title, 20, QFont::Bold));
  if (!searchHint.isEmpty()) {
    auto *search = new QLineEdit;
    search->setPlaceholderText(searchHint);
    search->setClearButtonEnabled(true);
    if (onSearch)
      QObject::connect(search, &QLineEdit::textChanged, search, onSearch);
    lay->addWidget(search);
  }
  auto *listHost = new QWidget;
  auto *list = new QVBoxLayout(listHost);
  list->setContentsMargins(0, 0, 0, 0);
  list->setSpacing(4);
  list->addStretch();
  lay->addWidget(scrollWrap(listHost), 1);
  *listOut = list;
  return panel;
}

QWidget *kvRow(const QString &key, const QString &value) {
  auto *w = new QWidget;
  auto *lay = hbox(w, 0, 12);
  lay->addWidget(muted(key, 12));
  lay->addStretch();
  auto *v = label(value, 13, QFont::Medium);
  v->setAlignment(Qt::AlignRight);
  v->setWordWrap(true);
  lay->addWidget(v);
  return w;
}

QWidget *miniBar(const QString &name, int percent) {
  auto *w = new QWidget;
  auto *lay = hbox(w, 0, 8);
  auto *n = muted(name, 11);
  n->setFixedWidth(30);
  lay->addWidget(n);
  auto *bar = new QProgressBar;
  bar->setRange(0, 100);
  bar->setValue(percent);
  bar->setFixedHeight(6);
  lay->addWidget(bar, 1);
  auto *v = muted(QStringLiteral("%1%").arg(percent), 11);
  v->setFixedWidth(34);
  lay->addWidget(v);
  return w;
}

// 真实空状态:一行标题 + 一行说明,无大图标(减法)。
QWidget *emptyState(const QString &title, const QString &sub = {}) {
  auto *w = new QWidget;
  auto *lay = vbox(w, 0, 3);
  lay->setContentsMargins(4, 10, 4, 10);
  lay->addWidget(label(title, 13, QFont::Medium, pal::kMuted));
  if (!sub.isEmpty()) {
    auto *s = muted(sub, 12);
    s->setWordWrap(true);
    lay->addWidget(s);
  }
  return w;
}

// ---- 真数据格式化 ----
QString formatTimeMs(qint64 ms) {
  if (ms <= 0)
    return {};
  const QDateTime dt = QDateTime::fromMSecsSinceEpoch(ms);
  const QDate today = QDate::currentDate();
  if (dt.date() == today)
    return dt.toString(QStringLiteral("HH:mm"));
  if (dt.date() == today.addDays(-1))
    return QStringLiteral("昨天 ") + dt.toString(QStringLiteral("HH:mm"));
  if (dt.date().year() == today.year())
    return dt.toString(QStringLiteral("M月d日"));
  return dt.toString(QStringLiteral("yyyy-MM-dd"));
}

QString formatRelativeMs(qint64 ms) {
  if (ms <= 0)
    return QStringLiteral("从未");
  const qint64 diffMin =
      (QDateTime::currentMSecsSinceEpoch() - ms) / 60000;
  if (diffMin < 1)
    return QStringLiteral("刚刚");
  if (diffMin < 60)
    return QStringLiteral("%1 分钟前").arg(diffMin);
  if (diffMin < 60 * 24)
    return QStringLiteral("%1 小时前").arg(diffMin / 60);
  return formatTimeMs(ms);
}

QString formatSize(qint64 bytes) {
  if (bytes < 0)
    return QStringLiteral("未知大小");
  if (bytes < 1024)
    return QStringLiteral("%1 B").arg(bytes);
  if (bytes < 1024 * 1024)
    return QStringLiteral("%1 KB").arg(bytes / 1024.0, 0, 'f', 1);
  if (bytes < 1024LL * 1024 * 1024)
    return QStringLiteral("%1 MB").arg(bytes / 1048576.0, 0, 'f', 1);
  return QStringLiteral("%1 GB").arg(bytes / 1073741824.0, 0, 'f', 2);
}

// message.kind:0 文本 1 图片 2 文件 3 视频 4 语音 5 系统
QString kindTag(qint64 kind) {
  switch (kind) {
  case 1: return QStringLiteral("[图片]");
  case 2: return QStringLiteral("[文件]");
  case 3: return QStringLiteral("[视频]");
  case 4: return QStringLiteral("[语音]");
  default: return {};
  }
}

QString previewOf(qint64 kind, const QString &text,
                  const QString &fileName) {
  const QString tag = kindTag(kind);
  if (!tag.isEmpty()) {
    const QString name = !fileName.isEmpty() ? fileName : text;
    return name.isEmpty() ? tag : tag + QLatin1Char(' ') + name;
  }
  return text;
}

// message.sendState:0 已送达 1 发送中 2 失败 3 已入队待投递
QString sendStateText(qint64 state) {
  switch (state) {
  case 0: return QStringLiteral("已送达");
  case 1: return QStringLiteral("发送中");
  case 2: return QStringLiteral("发送失败");
  case 3: return QStringLiteral("已排队待投递");
  default: return {};
  }
}

// message.fileState:0 无 1 待传输 2 传输中 3 已完成 4 失败
QString fileStateText(qint64 state) {
  switch (state) {
  case 1: return QStringLiteral("待传输");
  case 2: return QStringLiteral("传输中");
  case 3: return QStringLiteral("已完成");
  case 4: return QStringLiteral("传输失败");
  default: return QStringLiteral("待传输");
  }
}

QString shortFingerprint(const QString &fp) {
  if (fp.size() <= 12)
    return fp.isEmpty() ? QStringLiteral("—") : fp;
  return fp.left(6) + QStringLiteral("…") + fp.right(4);
}

QString formatPin(const QString &pin) {
  if (pin.size() == 6)
    return pin.left(3) + QLatin1Char(' ') + pin.mid(3);
  return pin.isEmpty() ? QStringLiteral("—") : pin;
}

// 中转 URL 校验(与内核 parse 口径一致:ws://|wss:// + host)。
// 空串合法=不连中转。返回空串表示通过,否则为具体原因。
QString validateRendezvousUrl(const QString &raw) {
  const QString url = raw.trimmed();
  if (url.isEmpty())
    return {};
  if (url.contains(QLatin1Char(' ')) || url.contains(QLatin1Char('\t')))
    return QStringLiteral("URL 不能含空格");
  const QUrl parsed(url);
  if (!parsed.isValid())
    return QStringLiteral("URL 格式无效:%1").arg(parsed.errorString());
  if (parsed.scheme() != QStringLiteral("ws") &&
      parsed.scheme() != QStringLiteral("wss"))
    return QStringLiteral("只支持 ws:// 或 wss:// 开头(当前:%1)")
        .arg(parsed.scheme().isEmpty() ? QStringLiteral("无协议头")
                                       : parsed.scheme());
  if (parsed.host().isEmpty())
    return QStringLiteral("URL 缺少主机名,如 wss://relay.example.com:8443/ws");
  if (parsed.port() == 0)
    return QStringLiteral("端口不能为 0");
  if (!parsed.userName().isEmpty() || !parsed.password().isEmpty())
    return QStringLiteral("URL 不要带账号密码,中转鉴权走设备身份签名");
  return {};
}

constexpr const char *kRendezvousSettingsKey = "rendezvous/url";

} // namespace

MainWindow::MainWindow(Engine *engine, const QString &engineError,
                       bool demoMode, QWidget *parent)
    : QMainWindow(parent), engine_(engine), engineError_(engineError),
      demoMode_(demoMode) {
  setWindowTitle(QStringLiteral("LittleLaw " LL_APP_VERSION));
  resize(1320, 840);
  screenCapture_ = new ScreenCapture(engine_, this);
  callMedia_ = new CallMedia(engine_, this);
  callMedia_->onRemoteVideo = [this](const QImage &image) {
    remoteVideoFrame_ = QPixmap::fromImage(image);
  };
  webrtc_ = new WebRtcSessions(engine_, this);
  screenCapture_->setWebRtc(webrtc_);
  callMedia_->setWebRtc(webrtc_);
  connect(webrtc_, &WebRtcSessions::logMessage, this,
          [this](const QString &text) { remoteLog(text); });
  connect(webrtc_, &WebRtcSessions::remoteFrameReady, this,
          [this](const QImage &image) {
            if (remoteState_ != RemoteState::Active || remoteRole_ != QStringLiteral("controller"))
              return;
            webrtcRemoteFrame_ = QPixmap::fromImage(image);
            webrtcRemoteFrameAtMs_ =
                QDateTime::currentMSecsSinceEpoch();
          });
  connect(webrtc_, &WebRtcSessions::callFrameReady, this,
          [this](const QImage &image) {
            remoteVideoFrame_ = QPixmap::fromImage(image);
          });
  connect(webrtc_, &WebRtcSessions::callAudioReady, this,
          [this](const QByteArray &pcm) {
            callMedia_->playRemotePcm(pcm);
          });
  connect(webrtc_, &WebRtcSessions::inputReceived, this,
          [this](const QJsonObject &event) {
            injectRemoteInput(event);
          });
  setMinimumSize(1060, 660);

  loadData();
  loadTrustedAccess();

  bg_ = new WashBackground;
  auto *root = hbox(bg_, 0, 0);
  root->addWidget(buildNav());

  pages_ = new QStackedWidget;
  pages_->addWidget(buildWorkbench());
  pages_->addWidget(buildDevices());
  pages_->addWidget(buildMessages());
  pages_->addWidget(buildFiles());
  pages_->addWidget(buildAssist());
  pages_->addWidget(buildSettings());
  root->addWidget(pages_, 1);
  setCentralWidget(bg_);

  // 状态栏:内核连接状态 + 数据来源标注(真数据/演示/未连接空状态)
  auto *bar = statusBar();
  bar->setSizeGripEnabled(false);
  const bool ok = engine_->isOpen();
  auto *status = new QWidget;
  auto *sl = hbox(status, 0, 7);
  sl->setContentsMargins(6, 0, 0, 0);
  sl->addWidget(dot(ok ? pal::kOnline : pal::kDanger));
  QString text;
  if (ok) {
    const QJsonObject info = engine_->info();
    text = QStringLiteral("内核已连接 · ABI v%1 · %2 · 指纹 %3…")
               .arg(engine_->abiVersion())
               .arg(info.value("deviceName").toString(),
                    info.value("fingerprint").toString().left(12));
  } else {
    text = QStringLiteral("内核未连接:%1")
               .arg(engineError_.isEmpty() ? QStringLiteral("未知原因")
                                            : engineError_);
  }
  sl->addWidget(label(text, 12, QFont::Normal, QColor("#43554f")));
  bar->addWidget(status);
  statusHint_ = muted(QString(), 12);
  // 长提示只在本标签内截断,不能把右侧常驻标注挤出窗口右缘。
  statusHint_->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
  statusHint_->setMinimumWidth(0);
  bar->addWidget(statusHint_, 1);
  const QString source = demoMode_ ? QStringLiteral("演示数据(--demo)")
                         : ok      ? QStringLiteral("真数据")
                                   : QStringLiteral("未连接 · 空状态");
  auto *sourceLabel = muted(source, 12);
  sourceLabel->setContentsMargins(0, 0, 8, 0);
  bar->addPermanentWidget(sourceLabel);

  applySkin(qBound(0, QSettings().value(QStringLiteral("ui/skin"), 0).toInt(),
                   kSkinCount - 1));
  showPage(0);
  if (!loadError_.isEmpty())
    hint(loadError_);

  // transport 事件轮询:真节点事件(新消息/在线变化/配对/发现)
  // 驱动刷新,设备真在线、消息到达即显示,不再靠手动刷新。
  if (realMode()) {
    pollTimer_ = new QTimer(this);
    connect(pollTimer_, &QTimer::timeout, this, &MainWindow::pollEvents);
    pollTimer_->start(1000);
  }
}

void MainWindow::pollEvents() {
  if (!realMode())
    return;
  ++pollRounds_;
  // 通话/远控媒体帧经 pollEvents 到达:会话期间 50ms drain,
  // 否则音频帧被 1s 批量卡顿;状态回放/发现检查/全量刷新
  // 仍按约 1s 节流,不把界面刷卡。
  const bool mediaActive = callMedia_->isRunning() ||
                           remoteState_ == RemoteState::Active;
  if (pollTimer_)
    pollTimer_->setInterval(mediaActive ? 50 : 1000);
  const bool slowRound = !mediaActive || pollRounds_ % 20 == 0;
  QString err;
  const QJsonObject out =
      engine_->call(QStringLiteral("engine.pollEvents"), {}, &err);
  if (!err.isEmpty())
    return;
  bool relevant = false;
  bool remoteChanged = false;
  QString note;
  for (const QJsonValue &v : out.value("events").toArray()) {
    const QJsonObject e = v.toObject();
    const QString type = e.value("type").toString();
    if (type == QStringLiteral("pairRequested") && autoAcceptPair_) {
      const QString requestId =
          e.value("pending").toObject().value("requestId").toString();
      if (!requestId.isEmpty()) {
        QString rerr;
        engine_->call(QStringLiteral("pairing.respond"),
                      QJsonObject{{"requestId", requestId}, {"accept", true}},
                      &rerr);
        note = QStringLiteral("已自动同意配对请求(自测)");
      }
    }
    if (type == QStringLiteral("pairCompleted")) {
      note = e.value("accepted").toBool()
                 ? QStringLiteral("配对成功,设备已在线")
                 : QStringLiteral("配对失败:%1")
                       .arg(e.value("message").toString());
    }
    if (type == QStringLiteral("answerDeliveryResult")) {
      note = e.value("ok").toBool()
                 ? QStringLiteral("应答码已直达对方,配对完成中")
                 : QStringLiteral("应答码直达失败(%1):%2,请让对方扫应答二维码")
                       .arg(e.value("host").toString(),
                            e.value("message").toString());
    }
    if (type == QStringLiteral("messageAdded") ||
        type == QStringLiteral("messageReceived")) {
      const QString sender = e.value("senderId").toString();
      if (!sender.isEmpty() && sender != myId_)
        notifyDesktop(QStringLiteral("LittleLaw 新消息"),
                      QStringLiteral("%1 发来一条消息").arg(peerName(sender)),
                      QStringLiteral("message"));
    }
    if (type == QStringLiteral("pairRequested"))
      notifyDesktop(QStringLiteral("LittleLaw 配对请求"),
                    QStringLiteral("有人请求与你配对,请核对安全码"),
                    QStringLiteral("pair"));
    if (type == QStringLiteral("callMediaFrame")) {
      // 对端音/视频帧直送播放器,不触发刷新。WebRTC
      // 已连通时帧走 PC,facade 帧忽略防双份播放。
      if (!webrtc_->callWebRtcConnected())
        callMedia_->onRemoteFrame(
            e.value("kind").toString(), e.value("codec").toString(),
            QByteArray::fromBase64(
                e.value("payloadBase64").toString().toLatin1()));
      continue;
    }
    if (type == QStringLiteral("callActions")) {
      webrtc_->handleCallActions(e.value("actions").toArray());
      continue;
    }
    if (type.startsWith(QStringLiteral("remoteWebRtc"))) {
      webrtc_->handleRemoteSignal(e);
      continue;
    }
    if (type == QStringLiteral("remoteInput")) {
      if (e.value("peerId").toString() == remotePeerId_)
        injectRemoteInput(e.value("event").toObject());
      continue;
    }
    if (type == QStringLiteral("remoteMediaFrame"))
      continue; // 远控画面只走 WebRTC,忽略旧帧通道事件
    // 通话事件:来电非模态弹窗(此前 QMessageBox::question
    // 模态阻塞 poll 循环,后续事件/进度全被堵住);结束带
    // reason 明示失败原因。状态回放见 syncCallRemoteState。
    if (type.startsWith(QStringLiteral("call"))) {
      const QString peerId = e.value("peerId").toString();
      const QString reason = e.value("reason").toString();
      if (type == QStringLiteral("callRequested")) {
        showIncomingCall(peerId, e.value("video").toBool());
        notifyDesktop(QStringLiteral("LittleLaw 来电"),
                      QStringLiteral("%1 请求与你通话").arg(peerName(peerId)),
                      QStringLiteral("remote"));
      } else if (type == QStringLiteral("callStateChanged") &&
                 e.value("state").toString() == QStringLiteral("incoming")) {
        showIncomingCall(peerId, e.value("video").toBool());
      } else if (type == QStringLiteral("callAccepted")) {
        note = QStringLiteral("对方已接听");
        showCallDialog(peerId, peerName(peerId));
      } else if (type == QStringLiteral("callRejected")) {
        note = QStringLiteral("对方拒绝了通话");
      } else if (type == QStringLiteral("callEnded")) {
        note = reason == QStringLiteral("timeout") ||
                       reason == QStringLiteral("noAnswer")
                   ? QStringLiteral("对方未接听(响铃超时),通话已结束")
               : reason == QStringLiteral("rejected") ||
                       reason == QStringLiteral("busy")
                   ? QStringLiteral("对方拒绝了通话")
               : reason.isEmpty() || reason == QStringLiteral("hangup")
                   ? QStringLiteral("通话已结束")
                   : QStringLiteral("通话已结束:%1").arg(reason);
      } else if (type == QStringLiteral("callSignalUndelivered") ||
                 type == QStringLiteral("callSignalDropped")) {
        note = QStringLiteral("通话信令未送达:对方可能离线或中转未连接");
      } else if (type == QStringLiteral("callIceRestarting")) {
        note = QStringLiteral("通话连接中断,正在重连…");
      } else if (type == QStringLiteral("callGlare")) {
        note = QStringLiteral("双方同时拨打,已保留本机呼叫");
      }
      relevant = true;
    }
    // 远控信令事件:邀请非模态弹窗带权限勾选;接受后自动
    // 打开独立远控窗口。
    if (e.value("module").toString() == QStringLiteral("remote") ||
        type.startsWith(QStringLiteral("remote")) ||
        type == QStringLiteral("publicRequested")) {
      const QString peerId = e.value("peerId").toString();
      remoteChanged = true;
      if (type == QStringLiteral("remoteRequested") ||
          type == QStringLiteral("requested")) {
        // A cancel can follow the request in this batch. Present only the final snapshot.
        relevant = true;
      } else if (type == QStringLiteral("publicRequested")) {
        remoteLog(QStringLiteral("收到临时协助申请,等待你确认"));
        note = QStringLiteral("有临时协助申请,请到协助页确认");
      } else if (type == QStringLiteral("remoteAccepted") ||
                 type == QStringLiteral("accepted")) {
        remoteState_ = RemoteState::Active;
        if (!peerId.isEmpty()) {
          remotePeerId_ = peerId;
          remotePeerName_ = peerName(peerId);
        }
        remoteLog(QStringLiteral("对方已接受协助,会话进行中"));
        note = QStringLiteral("协助会话已建立");
        // 本轮末从 remote.state 同步权限后再打开，避免抢焦点。
      } else if (type == QStringLiteral("remoteRequestRejected")) {
        // 新申请被内核拒绝（例如忙线），当前会话仍在进行。
        continue;
      } else if (type == QStringLiteral("remoteRejected") ||
                 type == QStringLiteral("rejected")) {
        remoteState_ = RemoteState::Idle;
        screenCapture_->stop();
        const QString reason = e.value("reason").toString();
        note = reason == "timeout" ? QStringLiteral("连接申请已过期")
             : reason == "busy" ? QStringLiteral("对方正在协助中，请稍后再试")
             : reason == "unattended_disabled" ? QStringLiteral("对方尚未为这台设备授权密钥访问")
             : reason == "password_incorrect" || reason == "password_required"
               ? QStringLiteral("密钥不正确，请检查后重试")
             : reason == "rate_limited" ? QStringLiteral("请求过于频繁，请稍后再试")
             : QStringLiteral("对方拒绝了协助请求");
        remoteLog(note);
      } else if (type == QStringLiteral("remoteEnded") ||
                 type == QStringLiteral("ended") ||
                 type == QStringLiteral("remoteRequestExpired")) {
        remoteState_ = RemoteState::Idle;
        screenCapture_->stop();
        remoteLog(QStringLiteral("协助会话已结束:%1")
                      .arg(e.value("message").toString()));
        note = QStringLiteral("协助会话已结束");
      } else if (type != QStringLiteral("remoteInput") &&
                 type != QStringLiteral("remoteMediaFrame")) {
        remoteLog(QStringLiteral("远控事件 %1").arg(type));
      }
      relevant = true;
    }
    // 传输进度:存表供文件页/聊天气泡显示;终态置 100% 并
    // 触发刷新。此前 progress/serveFinished 完全不存,
    // percent 恒 -1/旧值,多文件最后一个收完仍显示旧进度,
    // 要发下一个触发全量刷新才变。
    if (type == QStringLiteral("progress") ||
        type == QStringLiteral("serveStarted") ||
        type == QStringLiteral("serveFinished") ||
        type == QStringLiteral("receiveFinished")) {
      const QString fileId = e.value("fileId").toString();
      const qint64 total = e.value("totalBytes").toVariant().toLongLong();
      if (!fileId.isEmpty() && total > 0) {
        qint64 done = e.value("doneBytes").toVariant().toLongLong();
        const QString state = e.value("state").toString();
        if (type == QStringLiteral("serveFinished") ||
            type == QStringLiteral("receiveFinished") ||
            state == QStringLiteral("done"))
          done = total;
        if (type == QStringLiteral("serveStarted"))
          done = transferProgress_.value(fileId, {0, total}).first;
        transferProgress_[fileId] = {qBound<qint64>(0LL, done, total), total};
        if (done >= total || state == QStringLiteral("failed") ||
            state == QStringLiteral("cancelled"))
          relevant = true;
        else if (pages_ && pages_->currentIndex() == 3)
          relevant = true; // 文件页可见时进度即时上屏
      }
    }
    // 发现宣告每 3s 一份,只在设备集合变化时才值得刷新;
    // 其余事件(消息/在线/配对/传输终态)直接刷新。
    if (type != QStringLiteral("deviceDiscovered"))
      relevant = true;
  }
  if (!slowRound && !remoteChanged) {
    if (!note.isEmpty())
      hint(note);
    return;
  }
  // 状态回放兜底:事件错过时靠 call.state/remote.state
  // 补来电/邀请弹窗并同步远控会话状态。
  syncCallRemoteState();
  if (screenCapture_->isCapturing()) {
    const QString cap = screenCapture_->status();
    const bool bad = cap.contains(QStringLiteral("未送达")) ||
                     cap.contains(QStringLiteral("全黑"));
    // 只在好/坏翻转时提示,避免每帧失败刷屏;明细计数在
    // 被控窗与协助页会话卡。
    if (bad != captureBad_ && !cap.isEmpty()) {
      captureBad_ = bad;
      remoteLog(cap);
      hint(cap);
      relevant = true;
    }
  } else {
    captureBad_ = false;
  }
  // 自测配对:发现到目标名字即发起(只发一次)。
  if (!selftestPairName_.isEmpty() && !selftestPairStarted_) {
    const QJsonObject disc =
        engine_->call(QStringLiteral("discovery.current"), {}, &err);
    for (const QJsonValue &v : disc.value("devices").toArray()) {
      const QJsonObject info = v.toObject().value("info").toObject();
      if (info.value("deviceName").toString() == selftestPairName_) {
        selftestPairStarted_ = true;
        engine_->call(
            QStringLiteral("pairing.requestPair"),
            QJsonObject{{"deviceId", info.value("deviceId").toString()}},
            &err);
        note = QStringLiteral("已向「%1」发起配对(自测)").arg(selftestPairName_);
        relevant = true;
        break;
      }
    }
  }
  // 发现集合变化(新设备出现/消失)也刷新:与上次未配对数对比
  // 的粗粒度判断,避免每份宣告都重建页面打断输入。
  {
    const QJsonObject disc =
        engine_->call(QStringLiteral("discovery.current"), {}, &err);
    int unpaired = 0;
    for (const QJsonValue &v : disc.value("devices").toArray()) {
      const QString id =
          v.toObject().value("info").toObject().value("deviceId").toString();
      bool paired = false;
      for (const auto &d : devices_)
        if (d.deviceId == id)
          paired = true;
      if (!paired)
        ++unpaired;
    }
    if (unpaired != discoveredCount_)
      relevant = true;
  }
  if (relevant) {
    engine_->refreshInfo();
    refreshAll();
  }
  if (!note.isEmpty())
    hint(note);
}

void MainWindow::hint(const QString &text) {
  if (!statusHint_ || text.isEmpty() || statusHint_->text() == text)
    return;
  if (!hintTimer_) {
    hintTimer_ = new QTimer(this);
    hintTimer_->setSingleShot(true);
    connect(hintTimer_, &QTimer::timeout, this, [this] {
      statusHint_->clear();
      statusHint_->setToolTip(QString());
      if (remoteWindow_) {
        if (auto *notice = remoteWindow_->findChild<QLabel *>("remoteNotice"))
          notice->hide();
      }
    });
  }
  statusHint_->setTextFormat(Qt::PlainText);
  statusHint_->setText(text);
  statusHint_->setToolTip(text.toHtmlEscaped());
  if (remoteWindow_ && remoteWindow_->isVisible()) {
    if (auto *notice = remoteWindow_->findChild<QLabel *>("remoteNotice")) {
      notice->setText(text);
      notice->show();
    }
  }
  hintTimer_->start(4500);
}

void MainWindow::showPage(int index) {
  pages_->setCurrentIndex(index);
  if (index >= 0 && index < navButtons_.size())
    navButtons_[index]->setChecked(true);
}

void MainWindow::applySkin(int index) {
  skinIndex_ = index;
  QSettings().setValue(QStringLiteral("ui/skin"), index);
  bg_->setSkin(kSkins[index]);
  setStyleSheet(appStyleSheet(kSkins[index]));
  for (int i = 0; i < skinTiles_.size(); ++i) {
    skinTiles_[i]->setProperty("selected", i == index);
    skinTiles_[i]->style()->unpolish(skinTiles_[i]);
    skinTiles_[i]->style()->polish(skinTiles_[i]);
  }
  for (auto *t : toggles_)
    t->setAccent(kSkins[index].accent);
  refreshChat(); // 我方气泡氛围随皮肤
}

void MainWindow::setSelectedRows(QVector<ClickableFrame *> &rows, int index) {
  for (int i = 0; i < rows.size(); ++i) {
    rows[i]->setProperty("selected", i == index);
    rows[i]->style()->unpolish(rows[i]);
    rows[i]->style()->polish(rows[i]);
  }
}

void MainWindow::updateNavBadges() {
  // 工作台=待处理(配对请求+未读会话),消息=未读条数,设备=配对请求
  int unreadConvs = 0;
  for (const auto &c : conversations_)
    if (c.unread > 0)
      ++unreadConvs;
  const int badges[6] = {int(pendingPairings_.size()) + unreadConvs, int(pendingPairings_.size()),
                         totalUnread_, 0, 0, 0};
  for (int i = 0; i < navButtons_.size() && i < 6; ++i) {
    navButtons_[i]->setText(
        badges[i] > 0
            ? QStringLiteral("%1    · %2").arg(navLabels_[i]).arg(badges[i])
            : navLabels_[i]);
  }
}

void MainWindow::refreshAll() {
  const int cur = pages_ ? pages_->currentIndex() : 0;
  // 事件驱动刷新不能吃掉正在输入的草稿。
  const QString draft = chatInput_ ? chatInput_->text() : QString();
  const bool draftFocus = chatInput_ && chatInput_->hasFocus();
  const QString rvDraft =
      rendezvousInput_ ? rendezvousInput_->text() : QString();
  const bool rvFocus = rendezvousInput_ && rendezvousInput_->hasFocus();
  loadData();
  selDevice_ = qBound(0, selDevice_, qMax(0, int(devices_.size()) - 1));
  selConversation_ =
      qBound(0, selConversation_, qMax(0, int(conversations_.size()) - 1));
  selTransfer_ =
      qBound(0, selTransfer_, qMax(0, int(transfers_.size()) - 1));
  toggles_.clear();
  skinTiles_.clear();
  while (pages_->count() > 0) {
    QWidget *w = pages_->widget(0);
    pages_->removeWidget(w);
    w->deleteLater();
  }
  pages_->addWidget(buildWorkbench());
  pages_->addWidget(buildDevices());
  pages_->addWidget(buildMessages());
  pages_->addWidget(buildFiles());
  pages_->addWidget(buildAssist());
  pages_->addWidget(buildSettings());
  updateNavBadges();
  applySkin(skinIndex_);
  showPage(cur);
  if (chatInput_ && !draft.isEmpty()) {
    chatInput_->setText(draft);
    if (draftFocus)
      chatInput_->setFocus();
  }
  if (rendezvousInput_ && rvFocus) {
    rendezvousInput_->setText(rvDraft);
    rendezvousInput_->setFocus();
  }
}

bool MainWindow::openConversationForPeer(const QString &peerId) {
  for (int i = 0; i < conversations_.size(); ++i) {
    if (!conversations_[i].group && conversations_[i].peerId == peerId) {
      selConversation_ = i;
      showPage(2);
      refreshAll();
      showPage(2);
      return true;
    }
  }
  return false;
}

void MainWindow::syncClipboardToPeer(const Device &d) {
  if (!realMode()) {
    hint(QStringLiteral("内核未连接,剪贴板未同步"));
    return;
  }
  const QString text = QApplication::clipboard()->text();
  if (text.isEmpty()) {
    hint(QStringLiteral("本机剪贴板没有文本,无可同步"));
    return;
  }
  QString err;
  engine_->call(QStringLiteral("sync.sendClipboard"),
                QJsonObject{{"peerId", d.deviceId}, {"text", text}}, &err);
  hint(err.isEmpty()
           ? QStringLiteral("已把剪贴板同步到 %1").arg(d.name)
           : QStringLiteral("剪贴板同步失败:%1").arg(err));
}

bool MainWindow::notifEnabled(const QString &key, bool fallback) const {
  return QSettings().value(QStringLiteral("notifications/") + key, fallback)
      .toBool();
}

void MainWindow::notifyDesktop(const QString &title, const QString &text,
                               const QString &prefKey) {
  if (!notifEnabled(prefKey, true))
    return;
  const QString key = prefKey + text;
  const qint64 now = QDateTime::currentMSecsSinceEpoch();
  if (key == lastNotification_ && now - lastNotificationMs_ < 3500)
    return;
  lastNotification_ = key;
  lastNotificationMs_ = now;
  if (QApplication::applicationState() == Qt::ApplicationActive) {
    if (prefKey == QStringLiteral("message"))
      hint(text);
    return; // 前台已有会话提示或授权窗，避免再弹系统通知。
  }
  if (!QSystemTrayIcon::isSystemTrayAvailable())
    return; // 无托盘环境如实不弹,设置页有说明
  if (!tray_) {
    tray_ = new QSystemTrayIcon(windowIcon(), this);
    tray_->setToolTip(QStringLiteral("LittleLaw"));
  }
  tray_->show();
  tray_->showMessage(title, text, QSystemTrayIcon::Information, 5000);
}

QString MainWindow::peerName(const QString &deviceId) const {
  if (deviceId == myId_)
    return myName_.isEmpty() ? QStringLiteral("我") : myName_;
  for (const auto &d : devices_)
    if (d.deviceId == deviceId)
      return d.name;
  return deviceId.left(8) + QStringLiteral("…");
}

// ---------------------------------------------------------------- 数据加载
void MainWindow::loadData() {
  devices_.clear();
  conversations_.clear();
  transfers_.clear();
  pendingPairings_.clear();
  discovered_.clear();
  totalUnread_ = 0;
  discoveredCount_ = 0;
  fileStatsCount_ = 0;
  fileStatsBytes_ = 0;
  loadError_.clear();
  if (engine_->isOpen()) {
    const QJsonObject info = engine_->info();
    myId_ = info.value("deviceId").toString();
    myName_ = info.value("deviceName").toString();
  }
  if (demoMode_) {
    loadDemoData();
    return;
  }
  if (!engine_->isOpen())
    return; // 空状态,失败原因在状态栏
  loadRealData();
}

void MainWindow::loadDemoData() {
  devices_ = demoDevices();
  conversations_ = demoConversations();
  transfers_ = demoTransfers();
  for (const auto &c : conversations_)
    totalUnread_ += c.unread;
  pendingPairings_ = {{QStringLiteral("demo"), QStringLiteral("书房台式机"),
                       QStringLiteral("483920"), QString()}};
}

void MainWindow::loadRealData() {
  auto callArr = [this](const QString &method,
                        const QJsonObject &fields) -> QJsonArray {
    QString err;
    const QJsonObject out = engine_->call(method, fields, &err);
    if (!err.isEmpty()) {
      if (!loadError_.isEmpty())
        loadError_ += QStringLiteral(";");
      loadError_ += err;
      return {};
    }
    return out.value(QStringLiteral("result")).toArray();
  };

  // 设备:store.allPeers + sync.linkKind + pairing.pinFor(安全码)
  const QJsonArray peers = callArr(QStringLiteral("store.allPeers"), {});
  for (const QJsonValue &v : peers) {
    const QJsonObject p = v.toObject();
    Device d;
    d.deviceId = p.value("deviceId").toString();
    d.name = p.value("deviceName").toString();
    if (d.name.isEmpty())
      d.name = d.deviceId.left(8) + QStringLiteral("…");
    d.platform = p.value("platform").toString();
    d.model = p.value("deviceModel").toString();
    d.mine = p.value("isSelfDevice").toBool();
    const QString host = p.value("lastHost").toString();
    const qint64 port = p.value("lastPort").toVariant().toLongLong();
    d.address = host.isEmpty()
                    ? QStringLiteral("—")
                    : (port > 0 ? QStringLiteral("%1:%2").arg(host).arg(port)
                                : host);
    d.lastSeen = formatRelativeMs(
        p.value("lastSeenMs").toVariant().toLongLong());
    d.pairedAt = formatTimeMs(p.value("pairedAtMs").toVariant().toLongLong());
    if (d.pairedAt.isEmpty())
      d.pairedAt = QStringLiteral("—");
    d.fingerprint = shortFingerprint(p.value("certFingerprint").toString());
    QString err;
    const QJsonObject link = engine_->call(
        QStringLiteral("sync.linkKind"),
        QJsonObject{{"peerId", d.deviceId}}, &err);
    const QString kind = link.value("kind").toString();
    d.online = (kind == QStringLiteral("direct") ||
                kind == QStringLiteral("mailbox"));
    d.link = kind == QStringLiteral("direct")    ? QStringLiteral("直连")
             : kind == QStringLiteral("mailbox") ? QStringLiteral("中继")
                                                 : QStringLiteral("离线");
    // 连接模式契约:peer.route/routeLabel 优先,linkKind
    // 结果带 route 时以更新的为准;都缺失才由 linkKind 推导。
    d.route = p.value("route").toString();
    d.routeLabel = p.value("routeLabel").toString();
    if (!link.value("route").toString().isEmpty()) {
      d.route = link.value("route").toString();
      d.routeLabel = link.value("routeLabel").toString();
    }
    if (d.route.isEmpty())
      d.route = kind == QStringLiteral("direct")    ? QStringLiteral("lan")
                : kind == QStringLiteral("mailbox") ? QStringLiteral("relay")
                                                    : QStringLiteral("offline");
    if (d.route != QStringLiteral("offline"))
      d.online = true;
    const QString fp = p.value("certFingerprint").toString();
    if (fp.size() == 64) {
      const QJsonObject pin = engine_->call(
          QStringLiteral("pairing.pinFor"),
          QJsonObject{{"peerFingerprint", fp}}, &err);
      d.safetyCode = formatPin(pin.value("pin").toString());
    } else {
      d.safetyCode = QStringLiteral("—");
    }
    devices_.push_back(d);
  }
  std::stable_sort(devices_.begin(), devices_.end(),
                   [](const Device &a, const Device &b) {
                     return a.online > b.online;
                   });

  // 群组(会话命名 + 无消息群也给入口)
  const QJsonArray groups = callArr(QStringLiteral("store.allGroups"), {});
  QHash<QString, QString> groupNames;
  for (const QJsonValue &v : groups) {
    const QJsonObject g = v.toObject();
    groupNames.insert(g.value("id").toString(),
                      g.value("name").toString());
  }

  // 会话:store.conversationSummaries,按最后消息倒序;
  // 无消息的已配对设备/群补入口,方便发第一条。
  const QJsonArray summaries = callArr(
      QStringLiteral("store.conversationSummaries"),
      QJsonObject{{"myDeviceId", myId_}});
  QSet<QString> seenConv;
  for (const QJsonValue &v : summaries) {
    const QJsonObject s = v.toObject();
    Conversation c;
    c.convId = s.value("convId").toString();
    c.atMs = s.value("atMs").toVariant().toLongLong();
    c.time = formatTimeMs(c.atMs);
    c.unread = int(s.value("unread").toVariant().toLongLong());
    c.preview = previewOf(s.value("kind").toVariant().toLongLong(),
                          s.value("text").toString(),
                          s.value("fileName").toString());
    if (c.convId.startsWith(QStringLiteral("g:"))) {
      c.group = true;
      c.groupId = c.convId.mid(2);
      c.name = groupNames.value(c.groupId, QStringLiteral("群聊"));
    } else {
      const QStringList parts = c.convId.split(QLatin1Char(':'));
      c.peerId = parts.size() == 2
                     ? (parts[0] == myId_ ? parts[1] : parts[0])
                     : QString();
      c.name = c.peerId.isEmpty() ? c.convId : peerName(c.peerId);
    }
    seenConv.insert(c.convId);
    totalUnread_ += c.unread;
    conversations_.push_back(c);
  }
  std::stable_sort(conversations_.begin(), conversations_.end(),
                   [](const Conversation &a, const Conversation &b) {
                     return a.atMs > b.atMs;
                   });
  for (const Device &d : devices_) {
    // convIdFor(a,b)=排序后 "a:b",与 llcore Store::conv_id_for 一致
    const QString convId = myId_ < d.deviceId
                               ? myId_ + QLatin1Char(':') + d.deviceId
                               : d.deviceId + QLatin1Char(':') + myId_;
    if (seenConv.contains(convId))
      continue;
    Conversation c;
    c.convId = convId;
    c.peerId = d.deviceId;
    c.name = d.name;
    c.preview = QStringLiteral("还没有消息");
    conversations_.push_back(c);
  }
  for (auto it = groupNames.constBegin(); it != groupNames.constEnd(); ++it) {
    const QString convId = QStringLiteral("g:") + it.key();
    if (seenConv.contains(convId))
      continue;
    Conversation c;
    c.convId = convId;
    c.group = true;
    c.groupId = it.key();
    c.name = it.value().isEmpty() ? QStringLiteral("群聊") : it.value();
    c.preview = QStringLiteral("还没有消息");
    conversations_.push_back(c);
  }

  // 文件:store.listFileMessages(新→旧)+ fileStorageStats
  const QJsonArray files = callArr(QStringLiteral("store.listFileMessages"),
                                   QJsonObject{{"limit", 200}});
  for (const QJsonValue &v : files) {
    const QJsonObject m = v.toObject();
    Transfer t;
    t.fileName = m.value("fileName").toString();
    if (t.fileName.isEmpty())
      t.fileName = kindTag(m.value("kind").toVariant().toLongLong());
    const QString sender = m.value("senderId").toString();
    t.received = (sender != myId_);
    t.direction = t.received ? QStringLiteral("接收") : QStringLiteral("发送");
    const QString convId = m.value("convId").toString();
    if (convId.startsWith(QStringLiteral("g:"))) {
      t.peer = groupNames.value(convId.mid(2), QStringLiteral("群聊"));
    } else {
      const QStringList parts = convId.split(QLatin1Char(':'));
      const QString other = parts.size() == 2
                                ? (parts[0] == myId_ ? parts[1] : parts[0])
                                : sender;
      t.peer = peerName(other);
    }
    const qint64 fs = m.value("fileState").toVariant().toLongLong();
    t.state = fileStateText(fs);
    t.done = (fs == 3);
    // 实时进度来自 progress/serveFinished 事件表;终态 100%。
    const auto prog = transferProgress_.value(m.value("fileId").toString());
    if (!t.done && prog.second > 0 && prog.first >= prog.second) {
      t.done = true;
      t.state = QStringLiteral("已完成");
    }
    t.percent = t.done ? 100
                : prog.second > 0
                    ? int(qBound<qint64>(0LL, prog.first * 100 / prog.second, 100LL))
                    : -1;
    t.size = formatSize(m.value("fileSize").toVariant().toLongLong());
    t.time = formatTimeMs(m.value("createdAtMs").toVariant().toLongLong());
    t.filePath = m.value("filePath").toString();
    t.msgId = m.value("id").toString();
    t.fileId = m.value("fileId").toString();
    t.peerId = sender;
    transfers_.push_back(t);
  }
  {
    QString err;
    const QJsonObject stats =
        engine_->call(QStringLiteral("store.fileStorageStats"), {}, &err);
    if (err.isEmpty()) {
      fileStatsCount_ = stats.value("count").toVariant().toLongLong();
      fileStatsBytes_ = stats.value("bytes").toVariant().toLongLong();
    }
  }

  // 待处理配对请求 + 局域网发现(transport 真启动,真发现表)
  {
    QString err;
    const QJsonObject out =
        engine_->call(QStringLiteral("pairing.pendingRequests"), {}, &err);
    for (const QJsonValue &v : out.value("pending").toArray()) {
      const QJsonObject p = v.toObject();
      PendingPairing pp;
      pp.requestId = p.value("requestId").toString();
      pp.requesterName =
          p.value("requester").toObject().value("deviceName").toString();
      if (pp.requesterName.isEmpty())
        pp.requesterName = QStringLiteral("未知设备");
      pp.pin = p.value("pin").toString();
      pp.host = p.value("host").toString();
      pendingPairings_.push_back(pp);
    }
    const QJsonObject disc =
        engine_->call(QStringLiteral("discovery.current"), {}, &err);
    discoveredCount_ = 0;
    for (const QJsonValue &v : disc.value("devices").toArray()) {
      const QJsonObject d = v.toObject();
      const QJsonObject info = d.value("info").toObject();
      Discovered dd;
      dd.deviceId = info.value("deviceId").toString();
      dd.name = info.value("deviceName").toString();
      if (dd.name.isEmpty())
        dd.name = dd.deviceId.left(8) + QStringLiteral("…");
      dd.host = d.value("host").toString();
      dd.port = int(d.value("port").toVariant().toLongLong());
      dd.fingerprint = info.value("certFingerprint").toString();
      for (const auto &p : devices_)
        if (p.deviceId == dd.deviceId)
          dd.paired = true;
      if (!dd.paired)
        ++discoveredCount_;
      discovered_.push_back(dd);
    }
    const QJsonObject pub =
        engine_->call(QStringLiteral("remote.publicInfo"), {}, &err);
    publicRemote_ = pub.value(QStringLiteral("public")).toObject();
  }
}

// ---------------------------------------------------------------- 左导航
QWidget *MainWindow::buildNav() {
  auto *nav = new QFrame;
  nav->setObjectName(QStringLiteral("sidebar"));
  nav->setFixedWidth(216);
  auto *lay = vbox(nav, 18, 6);
  lay->setContentsMargins(16, 20, 12, 16);

  auto *brand = new QWidget;
  auto *bl = hbox(brand, 0, 10);
  bl->addWidget(new IconWidget(Icon::Shield, 26, QColor("#2c3f39")));
  auto *bt = new QVBoxLayout;
  bt->setSpacing(0);
  bt->addWidget(label(QStringLiteral("LittleLaw"), 16, QFont::Bold));
  bt->addWidget(muted(QStringLiteral("多设备协作 · 端到端加密"), 11));
  bl->addLayout(bt);
  lay->addWidget(brand);
  lay->addSpacing(14);

  // 个人卡:本机身份(engine.info 真数据)+ 扫一扫;
  // 氛围色随皮肤(personalCard),与 iOS 一致。
  auto *me = card();
  me->setObjectName(QStringLiteral("personalCard"));
  auto *ml = hbox(me, 0, 10);
  ml->setContentsMargins(12, 11, 10, 11);
  const QString myName = !myName_.isEmpty() ? myName_
                         : engine_->isOpen()
                             ? engine_->info().value("deviceName").toString()
                             : QStringLiteral("这台电脑");
  ml->addWidget(new Avatar(myName, 38));
  auto *mt = new QVBoxLayout;
  mt->setSpacing(1);
  mt->addWidget(label(myName, 13, QFont::DemiBold));
  auto *sub = new QWidget;
  auto *subL = hbox(sub, 0, 5);
  subL->addWidget(dot(engine_->isOpen() ? pal::kOnline : pal::kFaint, 7));
  subL->addWidget(muted(engine_->isOpen() ? QStringLiteral("已就绪")
                                          : QStringLiteral("内核未连接"),
                        11));
  mt->addWidget(sub);
  ml->addLayout(mt, 1);
  auto *scan = new QPushButton;
  scan->setObjectName(QStringLiteral("textBtn"));
  scan->setIcon(makeIcon(Icon::Scan, QColor("#43554f"), 20));
  scan->setIconSize(QSize(20, 20));
  scan->setToolTip(QStringLiteral("扫码配对"));
  scan->setCursor(Qt::PointingHandCursor);
  connect(scan, &QPushButton::clicked, this,
          [this] { showScanPair(false); });
  ml->addWidget(scan);
  lay->addWidget(me);
  lay->addSpacing(12);

  struct Item { Icon icon; QString text; };
  const Item items[] = {
      {Icon::Workbench, QStringLiteral("工作台")},
      {Icon::Device, QStringLiteral("设备")},
      {Icon::Message, QStringLiteral("消息")},
      {Icon::File, QStringLiteral("文件")},
      {Icon::Assist, QStringLiteral("协助")},
      {Icon::Settings, QStringLiteral("设置")},
  };
  auto *group = new QButtonGroup(this);
  group->setExclusive(true);
  for (int i = 0; i < 6; ++i) {
    auto *b = new QPushButton(items[i].text);
    b->setObjectName(QStringLiteral("nav"));
    b->setCheckable(true);
    b->setIcon(makeIcon(items[i].icon, QColor("#43554f"), 20));
    b->setIconSize(QSize(20, 20));
    b->setCursor(Qt::PointingHandCursor);
    group->addButton(b);
    navButtons_.push_back(b);
    navLabels_.push_back(items[i].text);
    lay->addWidget(b);
    connect(b, &QPushButton::clicked, this, [this, i] { showPage(i); });
  }
  updateNavBadges();
  lay->addStretch();
  auto *foot = muted(QStringLiteral("局域网优先 · 中继兜底\n数据只存在你的设备上"), 11);
  foot->setContentsMargins(12, 0, 0, 0);
  lay->addWidget(foot);
  return nav;
}

// ---------------------------------------------------------------- 工作台
QWidget *MainWindow::buildWorkbench() {
  auto *content = new QWidget;
  auto *lay = vbox(content, 26, 16);
  lay->setContentsMargins(28, 24, 28, 24);

  int onlineCount = 0;
  for (const auto &d : devices_)
    if (d.online)
      ++onlineCount;
  int unreadConvs = 0;
  for (const auto &c : conversations_)
    if (c.unread > 0)
      ++unreadConvs;
  const int pendingCount = int(pendingPairings_.size()) + unreadConvs;

  auto *head = new QWidget;
  auto *hl = hbox(head, 0, 12);
  auto *ht = new QVBoxLayout;
  ht->setSpacing(2);
  ht->addWidget(label(QStringLiteral("工作台"), 22, QFont::Bold));
  QString subtitle;
  if (demoMode_) {
    subtitle = QStringLiteral("4 台设备在线 · 3 件待处理 · 上次同步刚刚");
  } else if (!engine_->isOpen()) {
    subtitle = QStringLiteral("内核未连接,暂无数据");
  } else if (devices_.isEmpty()) {
    subtitle = QStringLiteral("还没有已配对设备 · 先配对一台设备");
  } else {
    subtitle = QStringLiteral("%1 台已配对设备 · %2 台在线 · %3 件待处理")
                   .arg(devices_.size())
                   .arg(onlineCount)
                   .arg(pendingCount);
  }
  ht->addWidget(muted(subtitle, 13));
  hl->addLayout(ht, 1);
  if (realMode()) {
    auto *refresh = ghostBtn(QStringLiteral("刷新"));
    connect(refresh, &QPushButton::clicked, this, [this] {
      refreshAll();
      hint(QStringLiteral("已从内核重新拉取数据"));
    });
    hl->addWidget(refresh);
  }
  auto *addBtn = ghostBtn(QStringLiteral("+ 添加设备"));
  connect(addBtn, &QPushButton::clicked, this,
          [this] { showScanPair(false); });
  hl->addWidget(addBtn);
  lay->addWidget(head);

  // 快捷动作一排
  auto *quick = new QWidget;
  auto *ql = hbox(quick, 0, 10);
  struct Q { Icon icon; QString text; int action; };
  const Q actions[] = {{Icon::Scan, QStringLiteral("扫码配对"), 0},
                       {Icon::Upload, QStringLiteral("发文件"), 1},
                       {Icon::Clipboard, QStringLiteral("同步剪贴板"), 2},
                       {Icon::Assist, QStringLiteral("远程协助"), 3}};
  for (const auto &a : actions) {
    auto *tile = new ClickableFrame;
    tile->setObjectName(QStringLiteral("tile"));
    auto *tl = hbox(tile, 0, 9);
    tl->setContentsMargins(16, 12, 16, 12);
    tl->addWidget(new IconWidget(a.icon, 20));
    tl->addWidget(label(a.text, 13, QFont::Medium));
    ql->addWidget(tile, 1);
    connect(tile, &ClickableFrame::clicked, this, [this, a] {
      if (a.action == 0) {
        showScanPair(false);
      } else if (a.action == 1) {
        showPage(2);
        pickAndSendFiles(false);
      } else if (a.action == 2) {
        // 同步剪贴板:选一台在线已配对设备真同步,不跳文件页冒充。
        QStringList names;
        QVector<Device> online;
        for (const auto &d : devices_)
          if (d.online) { online.push_back(d); names.push_back(d.name); }
        if (online.isEmpty()) {
          hint(QStringLiteral("没有在线已配对设备,剪贴板无处同步"));
          return;
        }
        bool ok = false;
        const QString picked = QInputDialog::getItem(
            this, QStringLiteral("同步剪贴板"),
            QStringLiteral("把本机剪贴板文本同步到:"), names, 0, false, &ok);
        if (ok)
          syncClipboardToPeer(online[names.indexOf(picked)]);
      } else {
        showPage(4);
      }
    });
  }
  lay->addWidget(quick);

  // 设备全景(真数据:已配对设备前 4 台)
  lay->addWidget(sectionTitle(QStringLiteral("我的设备")));
  if (devices_.isEmpty()) {
    auto *c = card();
    auto *cl = vbox(c, 16, 4);
    cl->addWidget(emptyState(
        QStringLiteral("还没有已配对设备"),
        demoMode_ ? QString()
                  : QStringLiteral("配对后,你的手机和电脑会显示在这里")));
    lay->addWidget(c);
  } else {
    auto *grid = new QGridLayout;
    grid->setSpacing(12);
    for (int i = 0; i < 4 && i < devices_.size(); ++i) {
      const Device &d = devices_[i];
      auto *c = card();
      auto *cl = vbox(c, 16, 9);
      auto *top = new QWidget;
      auto *tl = hbox(top, 0, 10);
      tl->addWidget(new Avatar(d.name, 38));
      auto *tt = new QVBoxLayout;
      tt->setSpacing(1);
      tt->addWidget(label(d.name, 14, QFont::DemiBold));
      const QString sub = d.model.isEmpty()
                              ? d.platform
                              : QStringLiteral("%1 · %2").arg(d.platform, d.model);
      tt->addWidget(muted(sub, 12));
      tl->addLayout(tt, 1);
      tl->addWidget(linkChip(d));
      cl->addWidget(top);
      if (d.battery >= 0)
        cl->addWidget(miniBar(QStringLiteral("电量"), d.battery));
      if (d.storage >= 0)
        cl->addWidget(miniBar(QStringLiteral("存储"), d.storage));
      if (d.battery < 0 && d.storage < 0)
        cl->addWidget(muted(
            d.online ? QStringLiteral("最近在线 %1").arg(d.lastSeen)
                     : QStringLiteral("最近在线 %1 · %2").arg(d.lastSeen, d.address),
            12));
      grid->addWidget(c, i / 2, i % 2);
    }
    lay->addLayout(grid);
  }

  // 待处理 + 最近协作
  auto *cols = new QWidget;
  auto *colL = hbox(cols, 0, 12);
  colL->setAlignment(Qt::AlignTop);

  auto *pending = card();
  auto *pl = vbox(pending, 16, 6);
  pl->addWidget(sectionTitle(QStringLiteral("待处理")));
  struct P { Icon icon; QString title, sub, action; int page; };
  QVector<P> pendings;
  if (demoMode_) {
    pendings = {
        {Icon::Scan, QStringLiteral("配对请求 · 书房台式机"),
         QStringLiteral("安全码 483 920,请核对后确认"), QStringLiteral("查看"), 1},
        {Icon::Upload, QStringLiteral("传输中 · 新版界面设计稿.zip"),
         QStringLiteral("发往林澈的手机 · 68%"), QStringLiteral("详情"), 3},
        {Icon::Archive, QStringLiteral("离线邮箱"),
         QStringLiteral("3 条消息待收取"), QStringLiteral("收取"), 2},
    };
  } else {
    for (const auto &pp : pendingPairings_)
      pendings.push_back(
          {Icon::Scan, QStringLiteral("配对请求 · %1").arg(pp.requesterName),
           QStringLiteral("安全码 %1,请核对后确认").arg(formatPin(pp.pin)),
           QStringLiteral("查看"), 1});
    for (const auto &c : conversations_)
      if (c.unread > 0)
        pendings.push_back({Icon::Message,
                            QStringLiteral("%1 · %2 条未读").arg(c.name).arg(c.unread),
                            c.preview, QStringLiteral("查看"), 2});
    for (const auto &t : transfers_)
      if (!t.done)
        pendings.push_back({Icon::Upload,
                            QStringLiteral("%1 · %2").arg(t.state, t.fileName),
                            QStringLiteral("%1 · %2 · %3")
                                .arg(t.direction, t.peer, t.size),
                            QStringLiteral("详情"), 3});
    if (discoveredCount_ > 0)
      pendings.push_back({Icon::Device,
                          QStringLiteral("发现 %1 台未配对设备").arg(discoveredCount_),
                          QStringLiteral("局域网内可配对"), QStringLiteral("查看"), 1});
  }
  if (pendings.isEmpty()) {
    pl->addWidget(emptyState(QStringLiteral("没有待处理事项")));
  } else {
    for (const auto &p : pendings.mid(0, 5)) {
      auto *row = new QWidget;
      auto *rl = hbox(row, 0, 11);
      rl->setContentsMargins(2, 7, 2, 7);
      rl->addWidget(new IconWidget(p.icon, 20));
      auto *rt = new QVBoxLayout;
      rt->setSpacing(1);
      auto *t = label(p.title, 13, QFont::Medium);
      t->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
      rt->addWidget(t);
      auto *s = muted(p.sub, 12);
      s->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
      rt->addWidget(s);
      rl->addLayout(rt, 1);
      auto *btn = ghostBtn(p.action);
      connect(btn, &QPushButton::clicked, this,
              [this, p] { showPage(p.page); });
      rl->addWidget(btn);
      pl->addWidget(row);
    }
  }
  colL->addWidget(pending, 3);

  auto *recent = card();
  auto *rl2 = vbox(recent, 16, 6);
  rl2->addWidget(sectionTitle(QStringLiteral("最近协作")));
  struct R { QString name, what, when; };
  QVector<R> recents;
  if (demoMode_) {
    recents = {
        {QStringLiteral("林澈"), QStringLiteral("收到设计稿 · 剪贴板已同步"), QStringLiteral("09:42")},
        {QStringLiteral("我的 iPhone"), QStringLiteral("照片备份 1.84 GB 进行中"), QStringLiteral("09:20")},
        {QStringLiteral("书房台式机"), QStringLiteral("远程协助 14 分钟"), QStringLiteral("昨天")},
        {QStringLiteral("苏小满"), QStringLiteral("发送安装包 38.4 MB"), QStringLiteral("09:05")},
    };
  } else {
    for (const auto &c : conversations_) {
      if (c.atMs <= 0)
        continue;
      recents.push_back({c.name, c.preview, c.time});
      if (recents.size() >= 4)
        break;
    }
  }
  if (recents.isEmpty()) {
    rl2->addWidget(emptyState(QStringLiteral("还没有消息往来"),
                              QStringLiteral("配对设备后,最近的会话会出现在这里")));
  } else {
    for (const auto &r : recents) {
      auto *row = new QWidget;
      auto *rowL = hbox(row, 0, 11);
      rowL->setContentsMargins(2, 7, 2, 7);
      rowL->addWidget(new Avatar(r.name, 34));
      auto *rt = new QVBoxLayout;
      rt->setSpacing(1);
      rt->addWidget(label(r.name, 13, QFont::Medium));
      auto *s = muted(r.what, 12);
      s->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
      rt->addWidget(s);
      rowL->addLayout(rt, 1);
      rowL->addWidget(label(r.when, 11, QFont::Normal, pal::kFaint));
      rl2->addWidget(row);
    }
  }
  colL->addWidget(recent, 2);
  lay->addWidget(cols);
  lay->addStretch();
  return scrollWrap(content);
}

// ---------------------------------------------------------------- 设备
QWidget *MainWindow::buildDevices() {
  auto *page = new QWidget;
  auto *lay = hbox(page, 0, 0);
  QVBoxLayout *list = nullptr;
  lay->addWidget(middlePanel(
      QStringLiteral("设备"), QStringLiteral("搜索设备"), &list,
      [this](const QString &text) {
        for (int i = 0; i < deviceRows_.size() && i < devices_.size(); ++i) {
          const Device &d = devices_[i];
          const QString hay = d.name + d.platform + d.model + d.address;
          deviceRows_[i]->setVisible(
              text.isEmpty() || hay.contains(text, Qt::CaseInsensitive));
        }
      }));
  deviceRows_.clear();
  if (devices_.isEmpty()) {
    list->insertWidget(list->count() - 1,
                       emptyState(QStringLiteral("还没有已配对设备"),
                                  engine_->isOpen()
                                      ? QStringLiteral("扫码或局域网发现配对后显示在这里")
                                      : QStringLiteral("内核未连接,无法读取设备")));
  }
  for (int i = 0; i < devices_.size(); ++i) {
    const Device &d = devices_[i];
    auto *row = listRow(new Avatar(d.name, 40), d.name,
                        QStringLiteral("%1 · %2")
                            .arg(d.platform, d.routeText()),
                        d.online ? QString() : d.lastSeen);
    list->insertWidget(list->count() - 1, row);
    deviceRows_.push_back(row);
    connect(row, &ClickableFrame::clicked, this, [this, i] {
      selDevice_ = i;
      setSelectedRows(deviceRows_, i);
      refreshDeviceDetail();
    });
  }
  // 局域网发现到的未配对设备:真发现表,可直接发起配对。
  for (const auto &dd : discovered_) {
    if (dd.paired)
      continue;
    auto *row = new QWidget;
    auto *rl = hbox(row, 0, 10);
    rl->setContentsMargins(12, 8, 12, 8);
    rl->addWidget(new Avatar(dd.name, 36));
    auto *tt = new QVBoxLayout;
    tt->setSpacing(1);
    tt->addWidget(label(dd.name, 13, QFont::DemiBold));
    tt->addWidget(muted(QStringLiteral("局域网发现 · %1:%2").arg(dd.host).arg(dd.port), 11));
    rl->addLayout(tt, 1);
    auto *pairBtn = primaryBtn(QStringLiteral("配对"));
    const QString targetId = dd.deviceId;
    const QString targetName = dd.name;
    connect(pairBtn, &QPushButton::clicked, this, [this, targetId, targetName] {
      QString err;
      engine_->call(QStringLiteral("pairing.requestPair"),
                    QJsonObject{{"deviceId", targetId}}, &err);
      hint(err.isEmpty()
               ? QStringLiteral("已向「%1」发起配对,等对方确认安全码").arg(targetName)
               : QStringLiteral("发起配对失败:%1").arg(err));
    });
    rl->addWidget(pairBtn);
    list->insertWidget(list->count() - 1, row);
  }
  auto *add = ghostBtn(QStringLiteral("＋ 配对新设备"));
  connect(add, &QPushButton::clicked, this,
          [this] { showScanPair(false); });
  list->insertWidget(list->count() - 1, add);
  auto *myCode = ghostBtn(QStringLiteral("我的二维码"));
  connect(myCode, &QPushButton::clicked, this,
          [this] { showScanPair(true); });
  list->insertWidget(list->count() - 1, myCode);
  auto *rescan = ghostBtn(QStringLiteral("重新发现局域网设备"));
  connect(rescan, &QPushButton::clicked, this, [this] {
    if (!realMode()) {
      hint(QStringLiteral("内核未连接,无法发现设备"));
      return;
    }
    QString err;
    engine_->call(QStringLiteral("engine.rescanDiscovery"), {}, &err);
    hint(err.isEmpty() ? QStringLiteral("正在重新发现局域网设备…")
                       : QStringLiteral("重新发现失败:%1").arg(err));
    refreshAll();
    showPage(1);
    // 回执要等对方宣告/回复:2.5 秒后再刷一次并报结果,
    // 仍为 0 时把最常见原因(防火墙/不在同一网络)说清,
    // 不让用户对着空列表猜。
    QTimer::singleShot(2500, this, [this] {
      if (!realMode())
        return;
      refreshAll();
      showPage(1);
      if (discoveredCount_ > 0)
        hint(QStringLiteral("发现 %1 台未配对设备").arg(discoveredCount_));
      else if (discovered_.isEmpty())
        hint(QStringLiteral(
            "仍未发现设备:确认同一 Wi-Fi、iOS 已允许本地网络;"
            "Windows 还需在防火墙放行本程序(见下方诊断)"));
    });
  });
  list->insertWidget(list->count() - 1, rescan);
  // 本机局域网地址(多网卡列全,真实局域网卡排前):
  // 手动配对时对方填此地址。
  list->insertWidget(list->count() - 1,
                     label(QStringLiteral("本机地址"), 13, QFont::DemiBold));
  const QStringList localAddrs = localLanAddresses();
  if (localAddrs.isEmpty()) {
    auto *noAddr = muted(QStringLiteral("未检测到局域网 IP"
                                        "(未连 Wi-Fi/局域网时手动配对不可用)"),
                         11);
    noAddr->setWordWrap(true);
    noAddr->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
    list->insertWidget(list->count() - 1, noAddr);
  } else {
    for (const QString &addr : localAddrs) {
      list->insertWidget(
          list->count() - 1,
          muted(QStringLiteral("%1 · 手动配对填此地址").arg(addr), 12));
    }
  }
  // 局域网发现诊断:端口/防火墙/绑定状态。Windows 发现不了
  // iOS 最常见是 Defender 防火墙未放行(首次启动弹窗点了
  // 取消,或网络被识别为公用),此前界面对此零提示。
  const QJsonObject info = engine_->info();
  const int discPort = info.value("discoveryPort").toInt(47521);
  const int grpcPort = info.value("grpcPort").toInt(47520);
  list->insertWidget(list->count() - 1,
                     label(QStringLiteral("局域网发现"), 13, QFont::DemiBold));
  auto *discHint = muted(
      QStringLiteral("发现走 UDP %1 广播/组播,连接走 TCP %2。"
                     "发现不到时:确认同一 Wi-Fi(路由器勿开 AP 隔离)、"
                     "iPhone 设置里已允许 LittleLaw 访问本地网络。")
          .arg(discPort)
          .arg(grpcPort),
      11);
  discHint->setWordWrap(true);
  discHint->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
  list->insertWidget(list->count() - 1, discHint);
#if defined(Q_OS_WIN)
  auto *fwHint = muted(
      QStringLiteral("Windows 防火墙需放行 littlelaw-qt.exe"
                     "(专用+公用网络)。首次启动弹窗若点了取消,"
                     "入站 UDP/TCP 会被拦,表现为发现不了 iOS。"),
      11);
  fwHint->setWordWrap(true);
  fwHint->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
  list->insertWidget(list->count() - 1, fwHint);
  auto *fwOpen = ghostBtn(QStringLiteral("打开 Windows 防火墙设置"));
  connect(fwOpen, &QPushButton::clicked, this, [this] {
    if (!QProcess::startDetached(QStringLiteral("control.exe"),
                                 {QStringLiteral("firewall.cpl")}))
      hint(QStringLiteral("打开防火墙设置失败:请从 Windows 安全中心"
                          "→ 防火墙和网络保护 → 允许应用通过防火墙"));
  });
  list->insertWidget(list->count() - 1, fwOpen);
  auto *fwCopy = ghostBtn(QStringLiteral("复制防火墙放行命令(管理员)"));
  connect(fwCopy, &QPushButton::clicked, this, [discPort, grpcPort] {
    const QString exe =
        QDir::toNativeSeparators(QCoreApplication::applicationFilePath());
    QApplication::clipboard()->setText(
        QStringLiteral(
            "netsh advfirewall firewall add rule name=\"LittleLaw\" "
            "dir=in action=allow program=\"%1\" enable=yes "
            "profile=any\n"
            "netsh advfirewall firewall add rule "
            "name=\"LittleLaw Discovery\" dir=in action=allow "
            "protocol=UDP localport=%2 profile=any\n"
            "netsh advfirewall firewall add rule "
            "name=\"LittleLaw Connect\" dir=in action=allow "
            "protocol=TCP localport=%3 profile=any")
            .arg(exe)
            .arg(discPort)
            .arg(grpcPort));
  });
  connect(fwCopy, &QPushButton::clicked, this, [this] {
    hint(QStringLiteral("已复制:以管理员身份打开终端粘贴执行后,"
                        "点「重新发现局域网设备」"));
  });
  list->insertWidget(list->count() - 1, fwCopy);
#endif
  auto *diag = ghostBtn(QStringLiteral("诊断发现连接"));
  connect(diag, &QPushButton::clicked, this, [this, discPort, grpcPort] {
    QStringList lines;
    QString err;
    const QJsonObject cfg =
        engine_->call(QStringLiteral("discovery.config"), {}, &err);
    lines << (err.isEmpty()
                  ? QStringLiteral("内核发现:已启用=%1 · UDP 端口 %2 · "
                                   "组播组 %3 · 协议 v%4")
                        .arg(cfg.value("enabled").toBool()
                                 ? QStringLiteral("是")
                                 : QStringLiteral("否"))
                        .arg(cfg.value("port").toInt(discPort))
                        .arg(cfg.value("multicastGroup").toString(),
                             cfg.value("protocolVersion").toString())
                  : QStringLiteral("内核发现配置读取失败:%1").arg(err));
    // UDP 绑定探针:独占绑定能成功=内核没在监听(绑定失败/
    // 被占用后未恢复);失败=端口已被占(通常是内核在监听,
    // 也可能是其他程序占用)。探针只绑本机端口,不发包。
    {
      QUdpSocket probe;
      if (probe.bind(QHostAddress::AnyIPv4, quint16(discPort),
                     QUdpSocket::DontShareAddress)) {
        lines << QStringLiteral(
            "UDP %1 监听:未监听(探针独占绑定成功)——内核发现 "
            "socket 绑定失败或被占用后未恢复,请重启应用;"
            "仍如此检查占用该端口的程序与防火墙")
                     .arg(discPort);
        probe.close();
      } else {
        lines << QStringLiteral(
            "UDP %1 监听:端口已被占用(通常是内核正在监听;"
            "若仍发现不了,可能是其他程序占用或防火墙拦截入站)")
                     .arg(discPort);
      }
    }
    // TCP 回环探针:连接端口本机可达性(只连 127.0.0.1)。
    {
      QTcpSocket tcp;
      tcp.connectToHost(QHostAddress::LocalHost, quint16(grpcPort));
      lines << (tcp.waitForConnected(500)
                    ? QStringLiteral("TCP %1 连接端口:本机可达").arg(grpcPort)
                    : QStringLiteral("TCP %1 连接端口:本机不可达(%2),"
                                     "内核服务未监听或被防火墙拦截")
                          .arg(grpcPort)
                          .arg(tcp.errorString()));
      tcp.abort();
    }
    const QStringList addrs = localLanAddresses();
    lines << (addrs.isEmpty()
                  ? QStringLiteral("本机局域网地址:无(未连局域网)")
                  : QStringLiteral("本机局域网地址:%1")
                        .arg(addrs.join(QStringLiteral("、"))));
    lines << QStringLiteral("当前发现表:%1 台(未配对 %2 台)")
                 .arg(discovered_.size())
                 .arg(discoveredCount_);
    lines << QStringLiteral(
        "仍发现不了:同一 Wi-Fi、路由器 AP 隔离关闭、iOS 本地"
        "网络权限已开;Windows 防火墙放行本程序(专用+公用),"
        "或改用扫码/手动 IP 配对。");
    QMessageBox::information(this, QStringLiteral("局域网发现诊断"),
                             lines.join(QStringLiteral("\n\n")));
  });
  list->insertWidget(list->count() - 1, diag);

  auto *detailHost = new QWidget;
  deviceDetail_ = vbox(detailHost, 26, 14);
  deviceDetail_->setContentsMargins(28, 24, 28, 24);
  lay->addWidget(scrollWrap(detailHost), 1);
  setSelectedRows(deviceRows_, selDevice_);
  refreshDeviceDetail();
  return page;
}

void MainWindow::refreshDeviceDetail() {
  if (!deviceDetail_)
    return;
  clearLayout(deviceDetail_);
  // 待确认配对请求(真数据:pairing.pendingRequests)
  for (const auto &pp : pendingPairings_) {
    auto *req = card();
    auto *rql = vbox(req, 20, 10);
    auto *rt = new QWidget;
    auto *rtl = hbox(rt, 0, 12);
    rtl->addWidget(new Avatar(pp.requesterName, 44));
    auto *rtt = new QVBoxLayout;
    rtt->setSpacing(2);
    rtt->addWidget(label(
        QStringLiteral("%1 请求与你配对").arg(pp.requesterName),
        15, QFont::DemiBold));
    rtt->addWidget(muted(
        QStringLiteral("安全码 %1 · 请与对方核对一致后再确认")
                        .arg(formatPin(pp.pin)),
        12));
    rtl->addLayout(rtt, 1);
    rtl->addWidget(chip(QStringLiteral("待确认"), pal::kWarn,
                        QColor("#f7ecd9")));
    rql->addWidget(rt);
    auto *ops = new QWidget;
    auto *ol = hbox(ops, 0, 9);
    auto *allow = primaryBtn(QStringLiteral("确认配对"));
    auto *deny = ghostBtn(QStringLiteral("拒绝"));
    connect(allow, &QPushButton::clicked, this, [this, pp] {
      if (demoMode_) {
        hint(QStringLiteral("已接受配对（演示）"));
        return;
      }
      QString err;
      engine_->call(QStringLiteral("pairing.respond"),
                    QJsonObject{{"requestId", pp.requestId},
                                {"accept", true}},
                    &err);
      if (!err.isEmpty()) {
        hint(QStringLiteral("确认配对失败:%1").arg(err));
        return;
      }
      refreshAll();
      hint(QStringLiteral("已确认配对,正在建立加密连接"));
    });
    connect(deny, &QPushButton::clicked, this, [this, pp] {
      if (demoMode_) {
        hint(QStringLiteral("已拒绝配对（演示）"));
        return;
      }
      QString err;
      engine_->call(QStringLiteral("pairing.respond"),
                    QJsonObject{{"requestId", pp.requestId},
                                {"accept", false}},
                    &err);
      if (!err.isEmpty()) {
        hint(QStringLiteral("拒绝失败:%1").arg(err));
        return;
      }
      refreshAll();
      hint(QStringLiteral("已拒绝本次配对请求"));
    });
    ol->addWidget(allow);
    ol->addWidget(deny);
    ol->addStretch();
    rql->addWidget(ops);
    deviceDetail_->addWidget(req);
  }


  if (devices_.isEmpty() || selDevice_ < 0 ||
      selDevice_ >= devices_.size()) {
    // 空状态:本机身份(真数据)+ 说明,无大图标
    if (engine_->isOpen()) {
      const QJsonObject info = engine_->info();
      auto *head = card();
      auto *hl = hbox(head, 0, 14);
      hl->setContentsMargins(20, 18, 20, 18);
      const QString name = info.value("deviceName").toString();
      hl->addWidget(new Avatar(name, 56));
      auto *ht = new QVBoxLayout;
      ht->setSpacing(3);
      ht->addWidget(label(name, 19, QFont::Bold));
      ht->addWidget(muted(
          QStringLiteral("本机 · %1").arg(info.value("deviceModel").toString()),
          13));
      ht->addWidget(muted(
          QStringLiteral("证书指纹 %1")
              .arg(shortFingerprint(info.value("fingerprint").toString())),
          12));
      hl->addLayout(ht, 1);
      deviceDetail_->addWidget(head);
    }
    deviceDetail_->addWidget(emptyState(
        QStringLiteral("还没有已配对设备"),
        QStringLiteral("在手机或另一台电脑上打开 LittleLaw,扫码即可配对")));
    deviceDetail_->addStretch();
    return;
  }
  const Device &d = devices_[selDevice_];

  auto *head = card();
  auto *hl = hbox(head, 0, 14);
  hl->setContentsMargins(20, 18, 20, 18);
  hl->addWidget(new Avatar(d.name, 56));
  auto *ht = new QVBoxLayout;
  ht->setSpacing(3);
  ht->addWidget(label(d.name, 19, QFont::Bold));
  const QString subParts =
      d.model.isEmpty() ? d.platform
                        : QStringLiteral("%1 · %2").arg(d.platform, d.model);
  ht->addWidget(muted(QStringLiteral("%1 · %2")
                          .arg(subParts,
                               d.mine ? QStringLiteral("我的设备")
                                      : QStringLiteral("已配对好友")),
                      13));
  hl->addLayout(ht, 1);
  hl->addWidget(linkChip(d));
  deviceDetail_->addWidget(head);

  // 协作面板:聊天只是设备协作的一种动作
  deviceDetail_->addWidget(sectionTitle(QStringLiteral("协作")));
  auto *grid = new QGridLayout;
  grid->setSpacing(10);
  struct A { Icon icon; QString text, sub; int page; };
  const A actions[] = {
      {Icon::Message, QStringLiteral("发消息"), QStringLiteral("端到端加密"), 2},
      {Icon::Upload, QStringLiteral("传文件"), QStringLiteral("直连优先"), 3},
      {Icon::Clipboard, QStringLiteral("剪贴板"), QStringLiteral("同步到这台设备"), 6},
      {Icon::Assist, QStringLiteral("远程协助"),
       d.viewOnly() ? QStringLiteral("查看屏幕或邀请对方帮忙") : QStringLiteral("操作、仅查看或邀请对方帮忙"), 7},
      {Icon::Phone, QStringLiteral("通话"), QStringLiteral("语音 · 视频"), -1},
  };
  for (int i = 0; i < int(sizeof(actions) / sizeof(actions[0])); ++i) {
    auto *tile = new ClickableFrame;
    tile->setObjectName(QStringLiteral("tile"));
    auto *tl = hbox(tile, 0, 11);
    tl->setContentsMargins(16, 14, 16, 14);
    tl->addWidget(new IconWidget(actions[i].icon, 22));
    auto *tt = new QVBoxLayout;
    tt->setSpacing(1);
    tt->addWidget(label(actions[i].text, 14, QFont::DemiBold));
    tt->addWidget(muted(actions[i].sub, 12));
    tl->addLayout(tt, 1);
    grid->addWidget(tile, i / 3, i == 4 ? 2 : i % 3, 1, i == 3 ? 2 : 1);
    const int page = actions[i].page;
    const Device dev = d;
    connect(tile, &ClickableFrame::clicked, this, [this, page, dev] {
      if (page == 2) {
        if (!openConversationForPeer(dev.deviceId))
          hint(QStringLiteral("还没有与 %1 的会话(演示数据无会话映射)")
                   .arg(dev.name));
      } else if (page == 3) {
        if (openConversationForPeer(dev.deviceId))
          pickAndSendFiles(false);
        else
          hint(QStringLiteral("还没有与 %1 的会话,无法发文件").arg(dev.name));
      } else if (page == 6) {
        syncClipboardToPeer(dev);
      } else if (page == 7) {
        openAssistForPeer(dev.deviceId.isEmpty() ? dev.name : dev.deviceId);
      } else if (page == -1) {
        showCallDialog(dev.deviceId, dev.name);
      } else if (page == -2) {
        QMessageBox::information(
            this, QStringLiteral("连接详情"),
            QStringLiteral("%1\n连接模式:%2\n地址:%3\n最近在线:%4\n"
                           "安全码:%5\n证书指纹:%6\n配对时间:%7")
                .arg(dev.name, dev.routeText(), dev.address, dev.lastSeen,
                     dev.safetyCode, dev.fingerprint, dev.pairedAt));
      } else {
        showPage(page);
      }
    });
  }
  deviceDetail_->addLayout(grid);

  auto *cols = new QWidget;
  auto *colL = hbox(cols, 0, 12);
  colL->setAlignment(Qt::AlignTop);

  auto *conn = card();
  auto *cl = vbox(conn, 18, 10);
  cl->addWidget(sectionTitle(QStringLiteral("连接详情")));
  QString linkText;
  if (d.online) {
    linkText = d.routeText();
  } else if (realMode()) {
    // 桌面壳传输层(UDP 发现/gRPC/中继 WS)尚未启动,链路状态如实标注
    linkText = QStringLiteral("未连接(对方离线或不在同一网络)");
  } else {
    linkText = QStringLiteral("离线");
  }
  cl->addWidget(kvRow(QStringLiteral("连接模式"), d.routeText()));
  cl->addWidget(kvRow(QStringLiteral("链路"), linkText));
  cl->addWidget(kvRow(QStringLiteral("地址"), d.address));
  cl->addWidget(kvRow(QStringLiteral("最近在线"), d.lastSeen));
  cl->addWidget(kvRow(QStringLiteral("安全码"), d.safetyCode));
  cl->addWidget(kvRow(QStringLiteral("证书指纹"), d.fingerprint));
  auto *verify = ghostBtn(QStringLiteral("核对安全码"));
  connect(verify, &QPushButton::clicked, this, [this, d] {
    hint(QStringLiteral("与 %1 当面或通话核对安全码 %2").arg(d.name, d.safetyCode));
  });
  auto *connOps = new QWidget;
  auto *connOpsL = hbox(connOps, 0, 9);
  connOpsL->addWidget(verify);
  auto *connDetail = ghostBtn(QStringLiteral("连接详情"));
  connect(connDetail, &QPushButton::clicked, this, [this, d] {
    QMessageBox::information(
        this, QStringLiteral("连接详情"),
        QStringLiteral("%1\n连接模式:%2\n地址:%3\n最近在线:%4\n"
                       "安全码:%5\n证书指纹:%6\n配对时间:%7")
            .arg(d.name, d.routeText(), d.address, d.lastSeen,
                 d.safetyCode, d.fingerprint, d.pairedAt));
  });
  connOpsL->addWidget(connDetail);
  connOpsL->addStretch();
  cl->addWidget(connOps);
  colL->addWidget(conn, 1);

  auto *state = card();
  auto *sl = vbox(state, 18, 10);
  sl->addWidget(sectionTitle(QStringLiteral("设备状态")));
  if (d.battery >= 0)
    sl->addWidget(miniBar(QStringLiteral("电量"), d.battery));
  if (d.storage >= 0)
    sl->addWidget(miniBar(QStringLiteral("存储"), d.storage));
  if (d.battery < 0 && d.storage < 0)
    sl->addWidget(muted(QStringLiteral("对方未共享电量与存储")));
  sl->addWidget(kvRow(QStringLiteral("加密"), QStringLiteral("端到端 · 证书锁定")));
  sl->addWidget(kvRow(QStringLiteral("配对时间"),
                      d.pairedAt.isEmpty() ? QStringLiteral("—")
                                           : d.pairedAt));
  auto *unpair = ghostBtn(QStringLiteral("解除配对"));
  unpair->setStyleSheet(QStringLiteral("color:#b34a42;"));
  connect(unpair, &QPushButton::clicked, this, [this, d] {
    if (!realMode()) {
      hint(QStringLiteral("解除配对需二次确认(演示)"));
      return;
    }
    const auto answer = QMessageBox::question(
        this, QStringLiteral("解除配对"),
        QStringLiteral("解除与「%1」的配对?本机将删除该设备的配对记录。")
            .arg(d.name));
    if (answer != QMessageBox::Yes)
      return;
    QString err;
    engine_->call(QStringLiteral("pairing.unpairLocal"),
                  QJsonObject{{"deviceId", d.deviceId}}, &err);
    if (!err.isEmpty()) {
      hint(QStringLiteral("解除配对失败:%1").arg(err));
      return;
    }
    refreshAll();
    hint(QStringLiteral("正在解除与「%1」的配对并通知对方").arg(d.name));
  });
  sl->addWidget(unpair, 0, Qt::AlignLeft);
  colL->addWidget(state, 1);
  deviceDetail_->addWidget(cols);
  deviceDetail_->addStretch();
}

// ---------------------------------------------------------------- 消息
QWidget *MainWindow::buildMessages() {
  auto *page = new QWidget;
  auto *lay = hbox(page, 0, 0);
  QVBoxLayout *list = nullptr;
  lay->addWidget(middlePanel(
      QStringLiteral("消息"), QStringLiteral("搜索会话 / 消息内容"), &list,
      [this](const QString &text) {
        for (int i = 0; i < convRows_.size() && i < conversations_.size();
             ++i) {
          const Conversation &c = conversations_[i];
          convRows_[i]->setVisible(
              text.isEmpty() ||
              (c.name + c.preview).contains(text, Qt::CaseInsensitive));
        }
      }));
  convRows_.clear();
  if (conversations_.isEmpty()) {
    list->insertWidget(list->count() - 1,
                       emptyState(QStringLiteral("还没有会话"),
                                  engine_->isOpen()
                                      ? QStringLiteral("配对设备后,这里会出现会话")
                                      : QStringLiteral("内核未连接,无法读取会话")));
  }
  for (int i = 0; i < conversations_.size(); ++i) {
    const Conversation &c = conversations_[i];
    auto *row = listRow(new Avatar(c.name, 42), c.name, c.preview, c.time,
                        c.unread);
    list->insertWidget(list->count() - 1, row);
    convRows_.push_back(row);
    connect(row, &ClickableFrame::clicked, this, [this, i] {
      selConversation_ = i;
      setSelectedRows(convRows_, i);
      refreshChat();
    });
  }
  auto *searchContent = ghostBtn(QStringLiteral("搜索消息内容"));
  connect(searchContent, &QPushButton::clicked, this, [this] {
    if (!realMode()) {
      hint(QStringLiteral("内核未连接,无法搜索消息"));
      return;
    }
    bool ok = false;
    const QString keyword = QInputDialog::getText(
        this, QStringLiteral("搜索消息"), QStringLiteral("关键词:"),
        QLineEdit::Normal, QString(), &ok);
    if (!ok || keyword.trimmed().isEmpty())
      return;
    QString err;
    const QJsonObject out = engine_->call(
        QStringLiteral("store.searchMessages"),
        QJsonObject{{"query", keyword.trimmed()}, {"limit", 50}}, &err);
    if (!err.isEmpty()) {
      QMessageBox::warning(this, QStringLiteral("搜索消息"),
                           QStringLiteral("搜索失败:%1").arg(err));
      return;
    }
    QStringList lines;
    for (const QJsonValue &v : out.value("result").toArray()) {
      const QJsonObject m = v.toObject();
      lines.push_back(QStringLiteral("%1:%2")
                          .arg(peerName(m.value("senderId").toString()),
                               m.value("text").toString().left(80)));
    }
    QMessageBox::information(
        this, QStringLiteral("搜索结果"),
        lines.isEmpty() ? QStringLiteral("没有匹配的消息")
                        : lines.join(QLatin1Char('\n')));
  });
  list->insertWidget(list->count() - 1, searchContent);
  auto *createGroup = ghostBtn(QStringLiteral("+ 建群"));
  connect(createGroup, &QPushButton::clicked, this, [this] {
    if (!realMode()) {
      hint(QStringLiteral("内核未连接,无法建群"));
      return;
    }
    if (devices_.isEmpty()) {
      hint(QStringLiteral("先配对设备,再建群"));
      return;
    }
    bool ok = false;
    const QString name = QInputDialog::getText(
        this, QStringLiteral("建群"), QStringLiteral("群名:"),
        QLineEdit::Normal, QString(), &ok);
    if (!ok || name.trimmed().isEmpty())
      return;
    QStringList names;
    for (const auto &d : devices_)
      names.push_back(d.name);
    const QString picked = QInputDialog::getItem(
        this, QStringLiteral("建群"),
        QStringLiteral("先选一位成员(之后可在群管理里继续加人以外的操作):"),
        names, 0, false, &ok);
    if (!ok)
      return;
    const Device member = devices_[names.indexOf(picked)];
    QString err;
    engine_->call(QStringLiteral("engine.createGroup"),
                  QJsonObject{{"name", name.trimmed()},
                              {"memberDeviceIds", QJsonArray{member.deviceId}}},
                  &err);
    if (!err.isEmpty()) {
      QMessageBox::warning(this, QStringLiteral("建群"),
                           QStringLiteral("建群失败:%1").arg(err));
      return;
    }
    refreshAll();
    showPage(2);
    hint(QStringLiteral("群「%1」已创建").arg(name.trimmed()));
  });
  list->insertWidget(list->count() - 1, createGroup);
  list->insertWidget(list->count() - 1,
                     muted(QStringLiteral("群聊是小圈子私聊,不做频道"), 11));

  auto *detail = new QWidget;
  auto *dl = vbox(detail, 0, 0);
  auto *head = new QFrame;
  head->setObjectName(QStringLiteral("toolbar"));
  auto *hl = hbox(head, 0, 11);
  hl->setContentsMargins(24, 13, 18, 13);
  chatTitle_ = label(QString(), 16, QFont::DemiBold);
  hl->addWidget(chatTitle_);
  chatRouteChip_ = chip(QString(), pal::kMuted, QColor("#edf1ef"));
  chatRouteChip_->hide();
  hl->addWidget(chatRouteChip_);
  hl->addWidget(chip(QStringLiteral("端到端加密"), QColor("#1e7a4c"),
                     QColor("#e2f2e7")));
  hl->addStretch();
  for (Icon icon : {Icon::Phone, Icon::Assist}) {
    auto *b = new QPushButton;
    b->setObjectName(QStringLiteral("textBtn"));
    b->setIcon(makeIcon(icon, QColor("#43554f"), 20));
    b->setIconSize(QSize(20, 20));
    b->setCursor(Qt::PointingHandCursor);
    b->setToolTip(icon == Icon::Phone ? QStringLiteral("语音通话")
                                      : QStringLiteral("远程协助"));
    connect(b, &QPushButton::clicked, this, [this, icon] {
      if (selConversation_ < 0 ||
          selConversation_ >= conversations_.size()) {
        hint(QStringLiteral("先选一个会话"));
        return;
      }
      const Conversation conv = conversations_[selConversation_];
      if (conv.group) {
        hint(QStringLiteral("群聊暂不支持通话/协助,请选私聊会话"));
        return;
      }
      if (icon == Icon::Assist) {
        openAssistForPeer(conv.peerId);
      } else {
        showCallDialog(conv.peerId, conv.name);
      }
    });
    hl->addWidget(b);
  }
  dl->addWidget(head);

  auto *chatHost = new QWidget;
  chatLayout_ = vbox(chatHost, 24, 10);
  chatLayout_->setContentsMargins(24, 8, 24, 16);
  dl->addWidget(scrollWrap(chatHost), 1);

  // 玻璃胶囊输入栏(iOS liquidGlassCapsule 的 Qt 逼近):
  // 图标/输入/发送同处一颗胶囊,输入框自身透明无边。
  auto *inputWrap = new QWidget;
  auto *iwl = hbox(inputWrap, 0, 0);
  iwl->setContentsMargins(20, 8, 20, 16);
  auto *inputBar = new QFrame;
  inputBar->setObjectName(QStringLiteral("composer"));
  softShadow(inputBar, 28, 32, 6);
  auto *il = hbox(inputBar, 0, 7);
  il->setContentsMargins(14, 7, 7, 7);
  iwl->addWidget(inputBar);
  const bool canSend = realMode() && !conversations_.isEmpty();
  for (Icon icon : {Icon::Plus, Icon::Image, Icon::Mic}) {
    auto *b = new QPushButton;
    b->setObjectName(QStringLiteral("textBtn"));
    b->setIcon(makeIcon(icon, QColor("#6d7f79"), 20));
    b->setIconSize(QSize(20, 20));
    b->setCursor(Qt::PointingHandCursor);
    b->setToolTip(icon == Icon::Plus    ? QStringLiteral("发送文件")
                  : icon == Icon::Image ? QStringLiteral("发送图片")
                                        : QStringLiteral("语音消息"));
    if (icon != Icon::Mic)
      b->setEnabled(demoMode_ || canSend);
    connect(b, &QPushButton::clicked, this, [this, icon] {
      if (icon == Icon::Mic) {
        hint(QStringLiteral("语音消息未接入:桌面壳暂无录音管线,"
                            "可先发音频文件"));
        return;
      }
      pickAndSendFiles(icon == Icon::Image);
    });
    il->addWidget(b);
  }
  chatInput_ = new QLineEdit;
  chatInput_->setObjectName(QStringLiteral("composerInput"));
  chatInput_->setPlaceholderText(
      demoMode_ ? QStringLiteral("发消息…(演示)")
      : canSend ? QStringLiteral("发消息…")
                : QStringLiteral("配对设备后可发消息"));
  chatInput_->setEnabled(demoMode_ || canSend);
  il->addWidget(chatInput_, 1);
  sendBtn_ = primaryBtn(QStringLiteral("发送"));
  sendBtn_->setEnabled(demoMode_ || canSend);
  il->addWidget(sendBtn_);
  connect(sendBtn_, &QPushButton::clicked, this, [this] { doSend(); });
  connect(chatInput_, &QLineEdit::returnPressed, this, [this] { doSend(); });
  dl->addWidget(inputWrap);

  lay->addWidget(detail, 1);
  setSelectedRows(convRows_, selConversation_);
  refreshChat();
  return page;
}

void MainWindow::doSend() {
  if (!chatInput_)
    return;
  const QString text = chatInput_->text().trimmed();
  if (text.isEmpty())
    return;
  if (demoMode_) {
    chatInput_->clear();
    auto *row = new QWidget;
    auto *rl = hbox(row, 0, 0);
    rl->addStretch();
    auto *bubble = new QLabel(text);
    bubble->setWordWrap(true);
    bubble->setFixedWidth(
        qMin(430, bubble->fontMetrics().horizontalAdvance(text) + 46));
    bubble->setStyleSheet(
        QStringLiteral("background:%1;border-radius:16px;padding:10px 14px;")
            .arg(kSkins[skinIndex_].bubble.name()));
    rl->addWidget(bubble);
    chatLayout_->insertWidget(chatLayout_->count() - 1, row);
    hint(QStringLiteral("已发送(演示回显)"));
    return;
  }
  if (!realMode() || selConversation_ < 0 ||
      selConversation_ >= conversations_.size()) {
    hint(QStringLiteral("内核未连接或未选中会话,无法发送"));
    return;
  }
  const Conversation conv = conversations_[selConversation_];
  QString err;
  QJsonObject outcome;
  if (conv.group) {
    outcome = engine_->call(QStringLiteral("sync.sendGroupText"),
                            QJsonObject{{"groupId", conv.groupId},
                                        {"text", text}},
                            &err);
  } else {
    outcome = engine_->call(QStringLiteral("sync.sendText"),
                            QJsonObject{{"peerId", conv.peerId},
                                        {"text", text}},
                            &err);
  }
  if (!err.isEmpty()) {
    // 如实报错,输入保留,不假装已发送
    hint(QStringLiteral("发送失败:%1").arg(err));
    return;
  }
  chatInput_->clear();
  const QJsonObject msg = outcome.value("message").toObject();
  const qint64 state = msg.value("sendState").toVariant().toLongLong();
  // transport 真投递:在线直达/中继,离线落库排队重连补投。
  const QString link = outcome.value("linkKind").toString();
  if (conv.group) {
    hint(QStringLiteral("已发送给群成员(离线成员上线后补投)"));
  } else if (link == QStringLiteral("direct")) {
    hint(QStringLiteral("已直连发送"));
  } else if (link == QStringLiteral("mailbox")) {
    hint(QStringLiteral("已发送(经中继)"));
  } else if (state == 3) {
    hint(QStringLiteral("对方离线,已排队,上线后自动补投"));
  } else {
    hint(QStringLiteral("已发送(%1)").arg(sendStateText(state)));
  }
  refreshAll(); // 会话预览/气泡从 store 重新拉,所见即落库结果
  showPage(2);
}

bool MainWindow::selftestSend(const QString &text) {
  showPage(2);
  if (!chatInput_ || !sendBtn_ || !sendBtn_->isEnabled())
    return false;
  chatInput_->setText(text);
  doSend();
  return chatInput_->text().isEmpty();
}

// 附件发送:transfer.sendFile{peerId|groupId,path,caption}。
// 内核 prepare_file_message 算 SHA-256 并落库,对方在线直传、
// 离线待对方上线拉取;此处只报落库结果,不冒充已送达。
bool MainWindow::doSendFile(const QString &path, const QString &caption,
                            QString *error) {
  auto fail = [error](const QString &msg) {
    if (error)
      *error = msg;
    return false;
  };
  if (demoMode_)
    return fail(QStringLiteral("演示模式不真发送文件"));
  if (!realMode())
    return fail(QStringLiteral("内核未连接,无法发送文件"));
  if (selConversation_ < 0 || selConversation_ >= conversations_.size())
    return fail(QStringLiteral("未选中会话,先选一个会话再发文件"));
  const QFileInfo fi(path);
  if (!fi.exists())
    return fail(QStringLiteral("文件不存在:%1").arg(path));
  if (!fi.isFile())
    return fail(QStringLiteral("不是普通文件(文件夹不能直接发):%1").arg(path));
  if (!fi.isReadable())
    return fail(QStringLiteral("文件不可读:%1").arg(path));
  const Conversation conv = conversations_[selConversation_];
  QJsonObject fields{{"path", fi.absoluteFilePath()}};
  if (!caption.isEmpty())
    fields.insert(QStringLiteral("caption"), caption);
  if (conv.group) {
    if (conv.groupId.isEmpty())
      return fail(QStringLiteral("群会话缺少 groupId,无法发送"));
    fields.insert(QStringLiteral("groupId"), conv.groupId);
  } else {
    if (conv.peerId.isEmpty())
      return fail(QStringLiteral("会话缺少对端 deviceId,无法发送"));
    fields.insert(QStringLiteral("peerId"), conv.peerId);
  }
  QString err;
  const QJsonObject outcome =
      engine_->call(QStringLiteral("transfer.sendFile"), fields, &err);
  if (!err.isEmpty())
    return fail(QStringLiteral("发送 %1 失败:%2").arg(fi.fileName(), err));
  if (outcome.value("message").toObject().isEmpty())
    return fail(QStringLiteral("发送 %1 失败:内核未返回消息").arg(fi.fileName()));
  return true;
}

void MainWindow::pickAndSendFiles(bool imagesOnly) {
  if (demoMode_) {
    hint(QStringLiteral("演示模式不真发送文件"));
    return;
  }
  if (!realMode() || conversations_.isEmpty()) {
    hint(QStringLiteral("内核未连接或还没有会话,无法发送文件"));
    return;
  }
  const QString startDir =
      QStandardPaths::writableLocation(QStandardPaths::DocumentsLocation);
  const QStringList paths = QFileDialog::getOpenFileNames(
      this,
      imagesOnly ? QStringLiteral("发送图片") : QStringLiteral("发送文件"),
      startDir,
      imagesOnly
          ? QStringLiteral("图片 (*.png *.jpg *.jpeg *.gif *.webp *.bmp);;"
                           "所有文件 (*)")
          : QStringLiteral("所有文件 (*)"));
  if (paths.isEmpty())
    return; // 用户取消,不打扰
  // 输入框文字作为第一份文件的说明(caption),发成功后清掉。
  const QString caption = chatInput_ ? chatInput_->text().trimmed() : QString();
  QStringList failures;
  int sent = 0;
  for (int i = 0; i < paths.size(); ++i) {
    QString err;
    if (doSendFile(paths[i], i == 0 ? caption : QString(), &err))
      ++sent;
    else
      failures.push_back(err);
  }
  if (sent > 0 && chatInput_)
    chatInput_->clear();
  if (!failures.isEmpty()) {
    QMessageBox::warning(
        this, QStringLiteral("文件发送"),
        QStringLiteral("成功 %1 个,失败 %2 个:\n%3")
            .arg(sent)
            .arg(failures.size())
            .arg(failures.join(QLatin1Char('\n'))));
  }
  if (sent > 0) {
    const Conversation conv = conversations_[selConversation_];
    hint(conv.group
             ? QStringLiteral("已发送 %1 个文件给群成员(离线成员上线后拉取)")
                   .arg(sent)
             : QStringLiteral("已发送 %1 个文件(对方离线时上线后自动拉取)")
                   .arg(sent));
    refreshAll(); // 气泡/文件页从 store 重新拉,所见即落库结果
    showPage(2);
  } else if (!failures.isEmpty()) {
    hint(failures.first());
  }
}

bool MainWindow::selftestSendFile(const QString &path) {
  showPage(2);
  for (int i = 0; i < conversations_.size(); ++i) {
    if (!conversations_[i].peerId.isEmpty() ||
        !conversations_[i].groupId.isEmpty()) {
      selConversation_ = i;
      break;
    }
  }
  QString err;
  const bool ok = doSendFile(path, QString(), &err);
  if (ok) {
    hint(QStringLiteral("已发送文件(自测):%1").arg(QFileInfo(path).fileName()));
    refreshAll();
    showPage(2);
  } else {
    hint(err);
  }
  return ok;
}

void MainWindow::refreshChat() {
  if (!chatLayout_)
    return;
  clearLayout(chatLayout_);
  if (conversations_.isEmpty() || selConversation_ < 0 ||
      selConversation_ >= conversations_.size()) {
    if (chatTitle_)
      chatTitle_->setText(QStringLiteral("消息"));
    chatLayout_->addWidget(
        emptyState(QStringLiteral("还没有会话"),
                   QStringLiteral("配对一台设备后,就可以在这里发消息")),
        0, Qt::AlignCenter);
    chatLayout_->addStretch();
    return;
  }
  const Conversation &conv = conversations_[selConversation_];
  if (chatTitle_)
    chatTitle_->setText(conv.name);
  if (chatRouteChip_) {
    const Device *peerDev = nullptr;
    for (const auto &d : devices_)
      if (!conv.group && !conv.peerId.isEmpty() &&
          d.deviceId == conv.peerId)
        peerDev = &d;
    if (peerDev) {
      chatRouteChip_->setText(peerDev->routeText());
      chatRouteChip_->show();
    } else {
      chatRouteChip_->hide();
    }
  }
  chatLayout_->addWidget(
      muted(QStringLiteral("消息端到端加密,只有你们能看"), 11), 0,
      Qt::AlignCenter);
  if (conv.group && realMode()) {
    auto *bar = new QWidget;
    auto *bl = hbox(bar, 0, 8);
    bl->addStretch();
    const Conversation group = conv;
    auto *rename = ghostBtn(QStringLiteral("群改名"));
    connect(rename, &QPushButton::clicked, this, [this, group] {
      bool ok = false;
      const QString name = QInputDialog::getText(
          this, QStringLiteral("群改名"), QStringLiteral("新群名:"),
          QLineEdit::Normal, group.name, &ok);
      if (!ok || name.trimmed().isEmpty())
        return;
      QString err;
      engine_->call(QStringLiteral("engine.renameGroup"),
                    QJsonObject{{"groupId", group.groupId},
                                {"name", name.trimmed()}},
                    &err);
      if (!err.isEmpty())
        QMessageBox::warning(this, QStringLiteral("群改名"),
                             QStringLiteral("改名失败:%1").arg(err));
      refreshAll();
      showPage(2);
    });
    auto *clip = ghostBtn(QStringLiteral("同步剪贴板到群"));
    connect(clip, &QPushButton::clicked, this, [this, group] {
      const QString text = QApplication::clipboard()->text();
      if (text.isEmpty()) {
        hint(QStringLiteral("本机剪贴板没有文本,未同步"));
        return;
      }
      QString err;
      engine_->call(QStringLiteral("sync.sendGroupClipboard"),
                    QJsonObject{{"groupId", group.groupId}, {"text", text}},
                    &err);
      hint(err.isEmpty() ? QStringLiteral("剪贴板已同步到群成员")
                         : QStringLiteral("同步失败:%1").arg(err));
    });
    auto *leave = ghostBtn(QStringLiteral("退群"));
    connect(leave, &QPushButton::clicked, this, [this, group] {
      if (QMessageBox::question(this, QStringLiteral("退群"),
                                QStringLiteral("退出群「%1」?").arg(group.name)) !=
          QMessageBox::Yes)
        return;
      QString err;
      engine_->call(QStringLiteral("engine.leaveGroup"),
                    QJsonObject{{"groupId", group.groupId}}, &err);
      if (!err.isEmpty())
        QMessageBox::warning(this, QStringLiteral("退群"),
                             QStringLiteral("退群失败:%1").arg(err));
      refreshAll();
      showPage(2);
    });
    auto *dissolve = ghostBtn(QStringLiteral("解散群"));
    connect(dissolve, &QPushButton::clicked, this, [this, group] {
      if (QMessageBox::question(
              this, QStringLiteral("解散群"),
              QStringLiteral("解散群「%1」?所有成员都会收到解散通知。")
                  .arg(group.name)) != QMessageBox::Yes)
        return;
      QString err;
      engine_->call(QStringLiteral("engine.dissolveGroup"),
                    QJsonObject{{"groupId", group.groupId}}, &err);
      if (!err.isEmpty())
        QMessageBox::warning(this, QStringLiteral("解散群"),
                             QStringLiteral("解散失败:%1").arg(err));
      refreshAll();
      showPage(2);
    });
    bl->addWidget(rename);
    bl->addWidget(clip);
    bl->addWidget(leave);
    bl->addWidget(dissolve);
    bl->addStretch();
    chatLayout_->addWidget(bar);
  }

  QVector<ChatMsg> msgs;
  if (demoMode_) {
    msgs = demoChat(conv.name);
  } else if (realMode()) {
    QString err;
    const QJsonObject out = engine_->call(
        QStringLiteral("store.listMessages"),
        QJsonObject{{"convId", conv.convId}, {"limit", 200}}, &err);
    if (!err.isEmpty()) {
      chatLayout_->addWidget(emptyState(QStringLiteral("读取消息失败"), err),
                             0, Qt::AlignCenter);
      chatLayout_->addStretch();
      return;
    }
    for (const QJsonValue &v : out.value("result").toArray()) {
      const QJsonObject m = v.toObject();
      ChatMsg cm;
      const QString sender = m.value("senderId").toString();
      cm.mine = (sender == myId_);
      cm.msgId = m.value("id").toString();
      cm.senderId = sender;
      cm.sendState = m.value("sendState").toVariant().toLongLong();
      cm.fileId = m.value("fileId").toString();
      cm.filePath = m.value("filePath").toString();
      cm.fileSize = m.value("fileSize").toVariant().toLongLong();
      cm.fileState = m.value("fileState").toVariant().toLongLong();
      const qint64 kind = m.value("kind").toVariant().toLongLong();
      cm.kind = kind;
      cm.system = (kind == 5);
      cm.text = m.value("text").toString();
      cm.time = formatTimeMs(m.value("createdAtMs").toVariant().toLongLong());
      if (conv.group && !cm.mine && !cm.system)
        cm.senderName = peerName(sender);
      if (kind >= 1 && kind <= 4) {
        cm.fileName = m.value("fileName").toString();
        if (cm.fileName.isEmpty())
          cm.fileName = kindTag(kind);
        const qint64 fs = m.value("fileState").toVariant().toLongLong();
        cm.fileMeta = QStringLiteral("%1 · %2")
                          .arg(formatSize(
                                   m.value("fileSize").toVariant().toLongLong()),
                               fileStateText(fs));
        const auto prog = transferProgress_.value(cm.fileId);
        if (fs == 3 || (prog.second > 0 && prog.first >= prog.second))
          cm.fileMeta += QStringLiteral(" · 100%");
        else if (prog.second > 0)
          cm.fileMeta += QStringLiteral(" · %1%")
                             .arg(qBound<qint64>(0LL, prog.first * 100 / prog.second, 100LL));
        if (kind == 4 && m.value("durationMs").toVariant().toLongLong() > 0)
          cm.fileMeta += QStringLiteral(" · %1 秒")
                             .arg(m.value("durationMs").toVariant().toLongLong() / 1000);
      }
      if (cm.mine && !cm.system) {
        // 群消息 sendState 不落三态(恒 0),不冒充已送达
        cm.stateText = conv.group
                           ? QStringLiteral("已落库 · 待投递")
                           : sendStateText(
                                 m.value("sendState").toVariant().toLongLong());
        if (m.value("read").toBool() && !conv.group)
          cm.stateText = QStringLiteral("对方已读");
      }
      msgs.push_back(cm);
    }
  }

  if (msgs.isEmpty()) {
    chatLayout_->addWidget(
        emptyState(QStringLiteral("还没有消息"),
                   QStringLiteral("发一条消息开始协作")),
        0, Qt::AlignCenter);
  }
  for (const ChatMsg &m : msgs) {
    if (m.system) {
      chatLayout_->addWidget(muted(m.text, 11), 0, Qt::AlignCenter);
      continue;
    }
    if (!m.senderName.isEmpty()) {
      auto *who = muted(m.senderName, 11);
      chatLayout_->addWidget(who, 0, Qt::AlignLeft);
    }
    auto *row = new QWidget;
    auto *rl = hbox(row, 0, 8);
    if (m.mine)
      rl->addStretch();
    else
      rl->addWidget(new Avatar(conv.name, 30), 0, Qt::AlignBottom);

    QWidget *bubble = nullptr;
    if (!m.fileName.isEmpty()) {
      auto *f = new ClickableFrame;
      f->setObjectName(QStringLiteral("card"));
      f->setFixedWidth(330);
      auto *fl = hbox(f, 0, 11);
      fl->setContentsMargins(14, 11, 14, 11);
      if (m.isMedia() && !m.filePath.isEmpty() &&
          QFileInfo::exists(m.filePath) && !m.isVideo()) {
        auto *thumb = new QLabel;
        // QImageReader 降采样解码到缩略图尺寸,高清图不全尺寸
        // 解码卡列表(2x 供高分屏)。
        QImageReader reader(m.filePath);
        reader.setAutoTransform(true);
        const QSize orig = reader.size();
        if (orig.isValid())
          reader.setScaledSize(
              orig.scaled(240, 168, Qt::KeepAspectRatioByExpanding));
        const QPixmap pix = QPixmap::fromImage(reader.read());
        if (!pix.isNull()) {
          thumb->setPixmap(pix);
          thumb->setFixedSize(120, 84);
          thumb->setScaledContents(true);
        } else {
          thumb->setText(QStringLiteral("图片"));
        }
        fl->addWidget(thumb);
      } else if (m.isVideo()) {
        auto *thumb = label(QStringLiteral("▶"), 22, QFont::DemiBold,
                            pal::kMuted);
        thumb->setFixedSize(52, 52);
        thumb->setAlignment(Qt::AlignCenter);
        fl->addWidget(thumb);
      } else {
        fl->addWidget(new IconWidget(Icon::File, 24));
      }
      if (m.isMedia()) {
        // 图片/视频点击直接全屏预览,不弹信息参数。
        QVector<MediaItem> media;
        int mediaIndex = 0;
        for (const ChatMsg &mm : msgs) {
          if (!mm.isMedia())
            continue;
          if (mm.msgId == m.msgId)
            mediaIndex = int(media.size());
          media.push_back({mm.fileName, mm.filePath, conv.name, mm.time,
                           fileStateText(mm.fileState), mm.msgId, mm.fileId,
                           mm.senderId, mm.kind, mm.fileSize, !mm.mine,
                           mm.fileState == 3});
        }
        connect(f, &ClickableFrame::clicked, this, [this, media, mediaIndex] {
          showMediaPreview(media, mediaIndex);
        });
      }
      auto *ft = new QVBoxLayout;
      ft->setSpacing(1);
      auto *fn = label(m.fileName, 13, QFont::Medium);
      fn->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
      ft->addWidget(fn);
      ft->addWidget(muted(m.fileMeta, 11));
      if (!m.text.isEmpty()) {
        auto *cap = muted(m.text, 12);
        cap->setWordWrap(true);
        ft->addWidget(cap);
      }
      fl->addLayout(ft, 1);
      bubble = f;
    } else {
      auto *b = new QLabel(m.text);
      b->setWordWrap(true);
      b->setFixedWidth(qMin(430, b->fontMetrics().horizontalAdvance(m.text) + 46));
      b->setStyleSheet(
          m.mine ? QStringLiteral(
                       "background:%1;border-radius:16px;padding:10px 14px;")
                       .arg(kSkins[skinIndex_].bubble.name())
                 : QStringLiteral("background:rgba(255,255,255,0.94);"
                                  "border:1px solid rgba(255,255,255,0.90);"
                                  "border-radius:16px;padding:10px 14px;"));
      bubble = b;
    }
    rl->addWidget(bubble);
    if (realMode() && !m.msgId.isEmpty()) {
      bubble->setContextMenuPolicy(Qt::CustomContextMenu);
      const ChatMsg msg = m;
      const Conversation conversation = conv;
      connect(bubble, &QWidget::customContextMenuRequested, this,
              [this, bubble, msg, conversation](const QPoint &pos) {
                QMenu menu;
                if (!msg.text.isEmpty())
                  menu.addAction(QStringLiteral("复制文本"), this, [msg] {
                    QApplication::clipboard()->setText(msg.text);
                  });
                menu.addAction(QStringLiteral("转发到其他会话/设备"), this,
                               [this, msg] {
                                 if (!msg.fileName.isEmpty())
                                   forwardFile(msg.filePath, msg.text);
                                 else
                                   forwardText(msg.text);
                               });
                if (!msg.filePath.isEmpty() &&
                    QFileInfo::exists(msg.filePath)) {
                  if (msg.filePath.endsWith(QStringLiteral(".llenc"))) {
                    menu.addAction(
                        QStringLiteral("一键解密导出并打开"), this,
                        [this, msg] {
                          decryptExportFile(msg.filePath, msg.fileName);
                        });
                  } else {
                    menu.addAction(
                        QStringLiteral("打开文件(明文原名)"), this,
                        [msg] {
                          QDesktopServices::openUrl(
                              QUrl::fromLocalFile(msg.filePath));
                        });
                  }
                }
                for (const QString &emoji :
                     {QStringLiteral("👍"), QStringLiteral("❤️"),
                      QStringLiteral("😂"), QStringLiteral("🎉")})
                  menu.addAction(QStringLiteral("回应 %1").arg(emoji), this,
                                 [this, msg, conversation, emoji] {
                    QString err;
                    engine_->call(
                        QStringLiteral("sync.setReaction"),
                        QJsonObject{{"convKey", conversation.convId},
                                    {"msgId", msg.msgId},
                                    {"emoji", emoji}},
                        &err);
                    hint(err.isEmpty() ? QStringLiteral("已回应 %1").arg(emoji)
                                       : QStringLiteral("回应失败:%1").arg(err));
                  });
                if (msg.mine && msg.kind == 0)
                  menu.addAction(QStringLiteral("编辑"), this,
                                 [this, msg] {
                    bool ok = false;
                    const QString text = QInputDialog::getText(
                        this, QStringLiteral("编辑消息"),
                        QStringLiteral("新内容:"), QLineEdit::Normal,
                        msg.text, &ok);
                    if (!ok || text.trimmed().isEmpty())
                      return;
                    QString err;
                    engine_->call(QStringLiteral("sync.editMessage"),
                                  QJsonObject{{"msgId", msg.msgId},
                                              {"text", text.trimmed()}},
                                  &err);
                    if (!err.isEmpty())
                      QMessageBox::warning(
                          this, QStringLiteral("编辑消息"),
                          QStringLiteral("编辑失败:%1").arg(err));
                    refreshAll();
                    showPage(2);
                  });
                if (msg.mine && msg.sendState == 2)
                  menu.addAction(QStringLiteral("重新发送"), this,
                                 [this, msg] {
                    QString err;
                    engine_->call(QStringLiteral("sync.resendMessage"),
                                  QJsonObject{{"msgId", msg.msgId}}, &err);
                    hint(err.isEmpty() ? QStringLiteral("已重新发送")
                                       : QStringLiteral("重发失败:%1").arg(err));
                    refreshAll();
                    showPage(2);
                  });
                menu.addAction(QStringLiteral("删除"), this,
                               [this, msg, conversation] {
                  if (QMessageBox::question(
                          this, QStringLiteral("删除消息"),
                          QStringLiteral("删除这条消息?")) != QMessageBox::Yes)
                    return;
                  QString err;
                  if (conversation.group)
                    engine_->call(
                        QStringLiteral("sync.deleteGroupMessages"),
                        QJsonObject{{"groupId", conversation.groupId},
                                    {"msgIds", QJsonArray{msg.msgId}}},
                        &err);
                  else
                    engine_->call(
                        QStringLiteral("sync.deleteMessages"),
                        QJsonObject{{"peerId", conversation.peerId},
                                    {"msgIds", QJsonArray{msg.msgId}}},
                        &err);
                  if (!err.isEmpty())
                    QMessageBox::warning(this, QStringLiteral("删除消息"),
                                         QStringLiteral("删除失败:%1").arg(err));
                  refreshAll();
                  showPage(2);
                });
                menu.exec(bubble->mapToGlobal(pos));
              });
    }
    if (!m.mine)
      rl->addStretch();
    chatLayout_->addWidget(row);
    QString meta = m.time;
    if (!m.stateText.isEmpty())
      meta += QStringLiteral(" · ") + m.stateText;
    auto *time = label(meta, 10, QFont::Normal,
                       m.stateText == QStringLiteral("发送失败")
                           ? pal::kDanger
                           : pal::kFaint);
    chatLayout_->addWidget(time, 0,
                           m.mine ? Qt::AlignRight : Qt::AlignLeft);
  }
  chatLayout_->addStretch();
}

// ---------------------------------------------------------------- 文件
QWidget *MainWindow::buildFiles() {
  auto *page = new QWidget;
  auto *lay = hbox(page, 0, 0);
  QVBoxLayout *list = nullptr;
  lay->addWidget(middlePanel(
      QStringLiteral("文件"), QStringLiteral("搜索传输任务"), &list,
      [this](const QString &text) {
        for (int i = 0; i < fileRows_.size() && i < transfers_.size(); ++i) {
          const Transfer &t = transfers_[i];
          fileRows_[i]->setVisible(
              text.isEmpty() ||
              (t.fileName + t.peer + t.state)
                  .contains(text, Qt::CaseInsensitive));
        }
      }));
  fileRows_.clear();
  if (transfers_.isEmpty()) {
    list->insertWidget(list->count() - 1,
                       emptyState(QStringLiteral("还没有文件往来"),
                                  engine_->isOpen()
                                      ? QStringLiteral("在会话里发送或接收文件后显示在这里")
                                      : QStringLiteral("内核未连接,无法读取文件")));
  }
  for (int i = 0; i < transfers_.size(); ++i) {
    const Transfer &t = transfers_[i];
    auto *row = listRow(new IconWidget(Icon::File, 24), t.fileName,
                        QStringLiteral("%1 · %2 · %3")
                            .arg(t.direction, t.peer, t.state),
                        t.percent >= 0 && !t.done
                            ? QStringLiteral("%1%").arg(t.percent)
                            : t.time);
    list->insertWidget(list->count() - 1, row);
    fileRows_.push_back(row);
    connect(row, &ClickableFrame::clicked, this, [this, i] {
      selTransfer_ = i;
      setSelectedRows(fileRows_, i);
      refreshFileDetail();
      // 图片/视频点击直接全屏预览(详情参数在预览感叹号里)。
      const Transfer &tr = transfers_[i];
      const QString ext =
          QFileInfo(tr.fileName).suffix().toLower();
      const bool isImage = QStringList{"jpg", "jpeg", "png", "gif", "webp",
                                       "bmp", "heic"}
                               .contains(ext);
      const bool isVideo = QStringList{"mp4", "mov", "mkv", "webm", "avi",
                                       "m4v"}
                               .contains(ext);
      if (isImage || isVideo) {
        QVector<MediaItem> media;
        int mediaIndex = 0;
        for (const Transfer &tt : transfers_) {
          const QString e = QFileInfo(tt.fileName).suffix().toLower();
          const bool img = QStringList{"jpg", "jpeg", "png", "gif", "webp",
                                       "bmp", "heic"}
                               .contains(e);
          const bool vid = QStringList{"mp4", "mov", "mkv", "webm", "avi",
                                       "m4v"}
                               .contains(e);
          if (!img && !vid)
            continue;
          if (tt.msgId == tr.msgId)
            mediaIndex = int(media.size());
          media.push_back({tt.fileName, tt.filePath, tt.peer, tt.time,
                           tt.state, tt.msgId, tt.fileId, tt.peerId,
                           vid ? 3 : 1, -1, tt.received, tt.done});
        }
        showMediaPreview(media, mediaIndex);
      }
    });
  }

  auto *detailHost = new QWidget;
  fileDetail_ = vbox(detailHost, 26, 14);
  fileDetail_->setContentsMargins(28, 24, 28, 24);
  lay->addWidget(scrollWrap(detailHost), 1);
  setSelectedRows(fileRows_, selTransfer_);
  refreshFileDetail();
  return page;
}

void MainWindow::refreshFileDetail() {
  if (!fileDetail_)
    return;
  clearLayout(fileDetail_);

  if (!transfers_.isEmpty() && selTransfer_ >= 0 &&
      selTransfer_ < transfers_.size()) {
    const Transfer &t = transfers_[selTransfer_];
    auto *head = card();
    auto *hl = vbox(head, 20, 10);
    auto *top = new QWidget;
    auto *tl = hbox(top, 0, 13);
    tl->addWidget(new IconWidget(Icon::Archive, 30));
    auto *tt = new QVBoxLayout;
    tt->setSpacing(2);
    auto *fn = label(t.fileName, 16, QFont::DemiBold);
    fn->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
    tt->addWidget(fn);
    tt->addWidget(muted(QStringLiteral("%1 · %2 · %3")
                            .arg(t.direction, t.peer, t.size),
                        12));
    tl->addLayout(tt, 1);
    tl->addWidget(chip(t.state,
                       t.done ? QColor("#1e7a4c")
                              : (t.state == QStringLiteral("传输失败")
                                     ? pal::kDanger
                                     : QColor("#14705f")),
                       QColor("#e8f3ec")));
    hl->addWidget(top);
    if (t.percent >= 0) {
      auto *bar = new QProgressBar;
      bar->setRange(0, 100);
      bar->setValue(t.percent);
      bar->setFixedHeight(7);
      hl->addWidget(bar);
    }
    QString meta = t.speed.isEmpty()
                       ? t.time
                       : QStringLiteral("%1 · %2").arg(t.speed, t.time);
    if (t.percent >= 0)
      meta += QStringLiteral(" · %1%").arg(t.percent);
    hl->addWidget(muted(meta, 12));
    auto *ops = new QWidget;
    auto *ol = hbox(ops, 0, 9);
    if (demoMode_) {
      for (const QString &op :
           {QStringLiteral("打开所在文件夹"), QStringLiteral("暂停"),
            QStringLiteral("取消传输")}) {
        auto *b = ghostBtn(op);
        connect(b, &QPushButton::clicked, this,
                [this, op] { hint(op + QStringLiteral("(演示)")); });
        ol->addWidget(b);
      }
    } else {
      const Transfer transfer = t;
      if (!t.filePath.isEmpty() && QFileInfo::exists(t.filePath) &&
          t.filePath.endsWith(QStringLiteral(".llenc"))) {
        auto *decrypt = primaryBtn(QStringLiteral("一键解密导出并打开"));
        connect(decrypt, &QPushButton::clicked, this, [this, transfer] {
          decryptExportFile(transfer.filePath, transfer.fileName);
        });
        ol->addWidget(decrypt);
        auto *forward = ghostBtn(QStringLiteral("转发"));
        connect(forward, &QPushButton::clicked, this, [this, transfer] {
          forwardFile(transfer.filePath, QString());
        });
        ol->addWidget(forward);
        ol->addWidget(muted(
            QStringLiteral("旧保险库加密文件 · %1").arg(t.filePath), 11));
      } else if (!t.filePath.isEmpty() && QFileInfo::exists(t.filePath)) {
        auto *openFile = ghostBtn(QStringLiteral("打开文件"));
        connect(openFile, &QPushButton::clicked, this, [this, transfer] {
          if (!QDesktopServices::openUrl(
                  QUrl::fromLocalFile(transfer.filePath)))
            hint(QStringLiteral("无法打开文件:%1(无关联程序?)")
                     .arg(transfer.filePath));
        });
        ol->addWidget(openFile);
        auto *open = ghostBtn(QStringLiteral("打开所在文件夹"));
        connect(open, &QPushButton::clicked, this, [this, transfer] {
          const QString dir = QFileInfo(transfer.filePath).absolutePath();
          if (!QDesktopServices::openUrl(QUrl::fromLocalFile(dir)))
            hint(QStringLiteral("无法打开文件夹:%1").arg(dir));
        });
        ol->addWidget(open);
        auto *forward = ghostBtn(QStringLiteral("转发"));
        connect(forward, &QPushButton::clicked, this, [this, transfer] {
          forwardFile(transfer.filePath, QString());
        });
        ol->addWidget(forward);
        ol->addWidget(muted(
            QStringLiteral("明文原名 · %1").arg(t.filePath), 11));
      } else if (t.received && !t.done && !t.msgId.isEmpty()) {
        auto *receive = primaryBtn(QStringLiteral("接收文件"));
        connect(receive, &QPushButton::clicked, this, [this, transfer] {
          QString err;
          engine_->call(QStringLiteral("transfer.receiveFile"),
                        QJsonObject{{"peerId", transfer.peerId},
                                    {"msgId", transfer.msgId}},
                        &err);
          hint(err.isEmpty() ? QStringLiteral("已开始接收 %1").arg(transfer.fileName)
                             : QStringLiteral("接收失败:%1").arg(err));
          refreshAll();
          showPage(3);
        });
        ol->addWidget(receive);
        if (!t.fileId.isEmpty()) {
          auto *cancel = ghostBtn(QStringLiteral("取消接收"));
          connect(cancel, &QPushButton::clicked, this, [this, transfer] {
            QString err;
            engine_->call(QStringLiteral("transfer.cancelReceive"),
                          QJsonObject{{"fileId", transfer.fileId}}, &err);
            hint(err.isEmpty() ? QStringLiteral("已取消接收")
                               : QStringLiteral("取消失败:%1").arg(err));
            refreshAll();
            showPage(3);
          });
          ol->addWidget(cancel);
        }
      } else {
        ol->addWidget(muted(QStringLiteral("文件本体不在本机(未下载或已清理)"), 12));
      }
    }
    ol->addStretch();
    hl->addWidget(ops);
    fileDetail_->addWidget(head);
  } else {
    fileDetail_->addWidget(emptyState(
        QStringLiteral("还没有文件往来"),
        QStringLiteral("接收到的文件会保存在本机,并在这里列出")));
  }

  auto *cols = new QWidget;
  auto *colL = hbox(cols, 0, 12);
  colL->setAlignment(Qt::AlignTop);

  auto *received = card();
  auto *rl = vbox(received, 18, 6);
  rl->addWidget(sectionTitle(QStringLiteral("已收文件")));
  struct F { QString name, meta; };
  QVector<F> files;
  if (demoMode_) {
    files = {
        {QStringLiteral("会议纪要-1220.pdf"), QStringLiteral("2.3 MB · 书房台式机")},
        {QStringLiteral("阳台的花.jpg"), QStringLiteral("4.1 MB · 苏小满")},
        {QStringLiteral("备份-20261219.llbk"), QStringLiteral("86 MB · 我的 iPhone")},
    };
  } else {
    for (const auto &t : transfers_) {
      if (!t.received || !t.done)
        continue;
      files.push_back({t.fileName,
                       QStringLiteral("%1 · %2").arg(t.size, t.peer)});
      if (files.size() >= 5)
        break;
    }
  }
  if (files.isEmpty()) {
    rl->addWidget(emptyState(QStringLiteral("暂无已收文件")));
  } else {
    for (const auto &f : files) {
      auto *row = new QWidget;
      auto *rowL = hbox(row, 0, 10);
      rowL->setContentsMargins(2, 6, 2, 6);
      rowL->addWidget(new IconWidget(Icon::File, 20));
      auto *ft = new QVBoxLayout;
      ft->setSpacing(1);
      auto *fn = label(f.name, 13, QFont::Medium);
      fn->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
      ft->addWidget(fn);
      ft->addWidget(muted(f.meta, 11));
      rowL->addLayout(ft, 1);
      rl->addWidget(row);
    }
  }
  rl->addWidget(kvRow(
      QStringLiteral("文件占用"),
      demoMode_ ? QStringLiteral("1.26 GB")
                : QStringLiteral("%1 个 · %2")
                      .arg(fileStatsCount_)
                      .arg(formatSize(fileStatsBytes_))));
  auto *clean = ghostBtn(QStringLiteral("清理已收文件"));
  connect(clean, &QPushButton::clicked, this, [this] {
    if (demoMode_) {
      hint(QStringLiteral("清理已收文件(演示模式不删真文件)"));
      return;
    }
    QStringList paths;
    for (const auto &t : transfers_)
      if (t.received && t.done && !t.filePath.isEmpty() &&
          QFileInfo::exists(t.filePath))
        paths.push_back(t.filePath);
    if (paths.isEmpty()) {
      hint(QStringLiteral("没有可清理的已收文件"));
      return;
    }
    if (QMessageBox::question(
            this, QStringLiteral("清理已收文件"),
            QStringLiteral("删除本机 %1 个已收文件本体?消息记录保留,"
                           "之后可重新向对方拉取。")
                .arg(paths.size())) != QMessageBox::Yes)
      return;
    int removed = 0;
    QStringList failures;
    for (const QString &path : paths) {
      if (QFile::remove(path))
        ++removed;
      else
        failures.push_back(path);
    }
    hint(failures.isEmpty()
             ? QStringLiteral("已清理 %1 个已收文件").arg(removed)
             : QStringLiteral("已清理 %1 个,%2 个删除失败(被占用?)")
                   .arg(removed)
                   .arg(failures.size()));
    refreshAll();
    showPage(3);
  });
  rl->addWidget(clean, 0, Qt::AlignLeft);
  colL->addWidget(received, 1);

  auto *clip = card();
  auto *cl = vbox(clip, 18, 6);
  cl->addWidget(sectionTitle(QStringLiteral("剪贴板历史")));
  if (demoMode_) {
    const F clips[] = {
        {QStringLiteral("会议链接 https://…"), QStringLiteral("书房台式机 · 昨天")},
        {QStringLiteral("取件码 8-2-4417"), QStringLiteral("我的 iPhone · 09:12")},
        {QStringLiteral("一段地址文字"), QStringLiteral("本机 · 周一")},
    };
    for (const auto &c : clips) {
      auto *row = new QWidget;
      auto *rowL = hbox(row, 0, 10);
      rowL->setContentsMargins(2, 6, 2, 6);
      rowL->addWidget(new IconWidget(Icon::Clipboard, 20));
      auto *ct = new QVBoxLayout;
      ct->setSpacing(1);
      ct->addWidget(label(c.name, 13, QFont::Medium));
      ct->addWidget(muted(c.meta, 11));
      rowL->addLayout(ct, 1);
      auto *copy = ghostBtn(QStringLiteral("复制"));
      const QString clipText = c.name;
      connect(copy, &QPushButton::clicked, this, [this, clipText] {
        QApplication::clipboard()->setText(clipText);
        hint(QStringLiteral("已复制到本机剪贴板(演示数据)"));
      });
      rowL->addWidget(copy);
      cl->addWidget(row);
    }
  } else {
    // llcore 不落剪贴板历史,无真数据源,如实空状态
    cl->addWidget(emptyState(QStringLiteral("暂无剪贴板记录"),
                             QStringLiteral("本机未保存剪贴板历史")));
  }
  cl->addWidget(muted(QStringLiteral("剪贴板只在已配对设备间加密同步"), 11));
  colL->addWidget(clip, 1);

  fileDetail_->addWidget(cols);
  fileDetail_->addStretch();
}

// ---------------------------------------------------------------- 协助
void MainWindow::openAssistForPeer(const QString &id) {
  if (remoteState_ != RemoteState::Idle) {
    showRemoteWindow();
    return;
  }
  assistTargetId_ = id;
  refreshAll();
  showPage(4);
}

QWidget *MainWindow::buildAssist() {
  auto *page = new QWidget;
  auto *lay = hbox(page, 0, 0);
  QVBoxLayout *list = nullptr;
  lay->addWidget(middlePanel(QStringLiteral("协助设备"), QString(), &list));
  QVector<ClickableFrame *> rows;
  int selected = -1;
  bool matched = false;
  for (int i = 0; i < devices_.size(); ++i) {
    const Device &d = devices_[i];
    const QString id = d.deviceId.isEmpty() ? d.name : d.deviceId;
    if (id == assistTargetId_) {
      selected = i;
      matched = true;
    } else if (!matched && (selected < 0 || (!devices_[selected].online && d.online))) {
      selected = i;
    } else if (!matched && d.online && !d.viewOnly() && devices_[selected].viewOnly()) {
      selected = i;
    }
    const QString subtitle = d.online ? d.routeText() : d.lastSeen;
    auto *row = listRow(new Avatar(d.name, 42), d.name, subtitle,
                        d.online ? QStringLiteral("在线") : QStringLiteral("离线"), 0);
    list->insertWidget(list->count() - 1, row);
    rows.push_back(row);
    row->setEnabled(remoteState_ == RemoteState::Idle && inviteAwaitingPeerId_.isEmpty());
    connect(row, &ClickableFrame::clicked, this, [this, id] {
      openAssistForPeer(id);
    });
  }
  if (selected >= 0)
    setSelectedRows(rows, selected);
  else
    list->insertWidget(list->count() - 1, muted(QStringLiteral("还没有配对设备"), 13));

  auto *detailHost = new QWidget;
  auto *dl = vbox(detailHost, 26, 14);
  dl->setContentsMargins(28, 16, 28, 16);

  auto *target = card();
  auto *tl = vbox(target, 22, 16);
  if (selected >= 0) {
    const Device d = devices_[selected];
    auto *top = new QHBoxLayout;
    top->setSpacing(14);
    top->addWidget(new Avatar(d.name, 52));
    auto *caption = new QVBoxLayout;
    auto *title = label(d.name, 21, QFont::DemiBold);
    title->setTextFormat(Qt::PlainText);
    title->setStyleSheet(QStringLiteral("font-size:20px;font-weight:600;background:transparent;"));
    title->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
    title->setToolTip(d.name);
    caption->addWidget(title);
    QStringList detail;
    if (!d.platform.isEmpty()) detail << d.platform;
    if (d.online && !d.routeText().isEmpty()) detail << d.routeText();
    detail << (d.mine ? QStringLiteral("我的设备") : QStringLiteral("已配对"));
    caption->addWidget(muted(detail.join(QStringLiteral("   ·   ")), 12));
    top->addLayout(caption, 1);
    auto *presence = d.online
        ? chip(QStringLiteral("在线"), QColor("#176344"), QColor("#e2f2e7"))
        : chip(QStringLiteral("离线"), pal::kMuted, QColor("#edf1ef"));
    top->addWidget(presence, 0, Qt::AlignVCenter);
    tl->addLayout(top);
    auto *ops = new QHBoxLayout;
    ops->setSpacing(10);
    auto *request = primaryBtn(QStringLiteral("申请连接"));
    auto *invite = ghostBtn(QStringLiteral("邀请对方帮我"));
    for (auto *action : {request, invite}) {
      action->setMinimumHeight(42);
      action->setEnabled(remoteState_ == RemoteState::Idle);
      ops->addWidget(action, 1);
    }
    const auto ask = [this, d](bool viewOnly) {
      if (demoMode_) {
        hint(QStringLiteral("已向 %1 申请%2（演示）").arg(d.name,
             viewOnly ? QStringLiteral("查看屏幕") : QStringLiteral("操作设备")));
        return;
      }
      remoteRequest(d, viewOnly);
    };
    connect(request, &QPushButton::clicked, this, [ask] { ask(false); });
    connect(invite, &QPushButton::clicked, this, [this, d] {
      if (demoMode_) hint(QStringLiteral("已邀请 %1 帮忙（演示）").arg(d.name));
      else remoteInviteControl(d);
    });
    tl->addLayout(ops);
    auto *help = muted(d.viewOnly()
        ? QStringLiteral("此设备仅支持共享应用内画面。邀请对方帮忙时，你仍可在本机确认操作权限。")
        : d.online
        ? QStringLiteral("申请时可选择权限或使用预授权密钥。选择“邀请对方帮我”会发送消息，稍后由你确认共享权限。")
        : QStringLiteral("设备离线，邀请消息会排队发送。建议等对方上线后再申请协助。"), 12);
    help->setWordWrap(true);
    tl->addWidget(help);
  } else {
    tl->addWidget(label(QStringLiteral("先和对方配对"), 18, QFont::DemiBold));
    tl->addWidget(muted(QStringLiteral("配对后即可申请协助，或使用下方的一次性验证码临时连接。"), 13));
    auto *pair = primaryBtn(QStringLiteral("配对设备"));
    connect(pair, &QPushButton::clicked, this, [this] { showScanPair(false); });
    tl->addWidget(pair, 0, Qt::AlignLeft);
  }
  target->setVisible(remoteState_ == RemoteState::Idle && inviteAwaitingPeerId_.isEmpty());
  dl->addWidget(target);

  if (realMode() && !demoMode_) {
    auto *access = card();
    auto *row = hbox(access, 16, 12);
    auto *summary = new QVBoxLayout;
    const QString peer = trustedAccess_.value("peerId").toString();
    const bool enabled = trustedAccess_.value("enabled").toBool();
    summary->addWidget(label(enabled ? QStringLiteral("本机密钥访问 · 已开启")
                                     : QStringLiteral("本机密钥访问 · 已关闭"), 15, QFont::DemiBold));
    QString text = QStringLiteral("只允许指定的已配对设备用密钥连接本机，无需逐次确认。");
    if (trustedLoadFailed_) text = QStringLiteral("预授权加载失败，请撤销旧配置或重新设置。");
    if (enabled) {
      auto p = trustedAccess_.value("permissions").toObject();
      QStringList scope{QStringLiteral("屏幕")};
      if (p.value("input").toBool()) scope << QStringLiteral("键鼠");
      if (p.value("clipboard").toBool()) scope << QStringLiteral("剪贴板");
      if (p.value("file").toBool()) scope << QStringLiteral("文件");
      text = QStringLiteral("%1 · %2   /   %3").arg(peerName(peer), peer.right(6), scope.join("、"));
    }
    auto *note = muted(text, 12);
    note->setTextFormat(Qt::PlainText);
    note->setWordWrap(true);
    summary->addWidget(note);
    row->addLayout(summary, 1);
    if (enabled || trustedLoadFailed_) {
      auto *revoke = ghostBtn(QStringLiteral("撤销"));
      connect(revoke, &QPushButton::clicked, this, &MainWindow::revokeTrustedAccess);
      row->addWidget(revoke);
    }
    if (selected >= 0 && remoteState_ == RemoteState::Idle) {
      auto *set = ghostBtn(enabled ? QStringLiteral("重新设置") : QStringLiteral("设置密钥"));
      connect(set, &QPushButton::clicked, this, [this, d = devices_[selected]] { configureTrustedAccess(d); });
      row->addWidget(set);
    }
    dl->addWidget(access);
  }

  // 页面随设备状态重建，展开状态由主窗口保留。
  const auto fold = [](QWidget *panel, const QString &title, bool *expanded) {
    auto *outer = vbox(panel, 12, 12);
    auto *toggle = ghostBtn(title);
    toggle->setCheckable(true);
    toggle->setChecked(*expanded);
    toggle->setMinimumHeight(36);
    toggle->setStyleSheet(QStringLiteral("text-align:left; padding-left:10px;"));
    auto *body = new QWidget;
    outer->addWidget(toggle);
    outer->addWidget(body);
    auto update = [toggle, body, expanded](bool open) {
      *expanded = open;
      toggle->setIcon(toggle->style()->standardIcon(open ? QStyle::SP_ArrowDown : QStyle::SP_ArrowRight));
      body->setVisible(open);
    };
    QObject::connect(toggle, &QPushButton::toggled, body, update);
    update(*expanded);
    return vbox(body, 6, 10);
  };
  auto *apply = card();
  auto *al = fold(apply, QStringLiteral("共享屏幕时的默认权限"), &assistPermsExpanded_);
  struct Perm { QString name, sub; bool *slot; };
  const Perm perms[] = {
      {QStringLiteral("允许对方操作"), QStringLiteral("鼠标与键盘"), &permInput_},
      {QStringLiteral("同步剪贴板"), QStringLiteral("允许对方发送剪贴板内容"), &permClipboard_},
      {QStringLiteral("传输文件"), QStringLiteral("允许对方发送文件"), &permFile_},
  };
  for (const auto &p : perms) {
    auto *row = new QWidget;
    auto *rowL = hbox(row, 0, 12);
    auto *pt = new QVBoxLayout;
    pt->setSpacing(1);
    pt->addWidget(label(p.name, 13, QFont::Medium));
    pt->addWidget(muted(p.sub, 11));
    rowL->addLayout(pt, 1);
    auto *sw = new ToggleSwitch(*p.slot);
    toggles_.push_back(sw);
    bool *slot = p.slot;
    connect(sw, &ToggleSwitch::toggled, this, [this, slot](bool on) {
      *slot = on;
      hint(QStringLiteral("已更新默认选项，下次共享时仍需确认"));
    });
    rowL->addWidget(sw);
    al->addWidget(row);
  }
  dl->addWidget(apply);

  // 远控会话:只留状态与进入独立界面入口(画面/操作不重复)
  auto *session = card();
  auto *ssl = vbox(session, 20, 10);
  ssl->setContentsMargins(20, 14, 20, 14);
  auto *sHead = new QWidget;
  auto *shl = hbox(sHead, 0, 9);
  shl->addWidget(sectionTitle(QStringLiteral("远控会话")));
  const QString stateText =
      remoteState_ == RemoteState::Idle       ? (inviteAwaitingPeerId_.isEmpty()
          ? QStringLiteral("共享中") : QStringLiteral("等待对方响应"))
      : remoteState_ == RemoteState::Requesting
          ? QStringLiteral("等待 %1 授权").arg(remotePeerName_)
      : remoteState_ == RemoteState::Incoming
          ? QStringLiteral("%1 请求协助,待你授权").arg(remotePeerName_)
          : QStringLiteral("与 %1 协助中").arg(remotePeerName_);
  shl->addWidget(chip(stateText,
                      remoteState_ == RemoteState::Active
                          ? QColor("#1e7a4c")
                          : pal::kMuted,
                      remoteState_ == RemoteState::Active
                          ? QColor("#e2f2e7")
                          : QColor("#edf1ef")));
  shl->addStretch();
  // 接受/拒绝/断开只在邀请弹窗与独立远控/被控窗口,协助页
  // 只留状态与进入入口,不再重复画面区与操作区。
  if (remoteState_ != RemoteState::Idle) {
    auto *open = primaryBtn(
        remoteState_ == RemoteState::Incoming
            ? QStringLiteral("查看协助邀请")
        : remoteState_ == RemoteState::Requesting
            ? QStringLiteral("查看申请状态")
        : remoteRole_ == QStringLiteral("host")
            ? QStringLiteral("查看共享状态")
            : QStringLiteral("返回远控画面"));
    connect(open, &QPushButton::clicked, this,
            [this] { showRemoteWindow(); });
    shl->addWidget(open);
  }
  ssl->addWidget(sHead);
  if (remoteState_ != RemoteState::Idle)
    ssl->addWidget(muted(
      remoteState_ == RemoteState::Active
          ? (remoteRole_ == QStringLiteral("host")
                 ? QStringLiteral("你正在被协助:共享状态、已授予权限与"
                                  "一键断开在被控窗口。")
                 : QStringLiteral("协助中:对方画面与操作工具栏在远控窗口"
                                  "(横屏)。"))
          : QStringLiteral("连接后将自动打开远控窗口，可随时断开。"),
      12));
  if (!inviteAwaitingPeerId_.isEmpty() &&
      remoteState_ == RemoteState::Idle) {
    auto *waitRow = new QWidget;
    auto *waitL = hbox(waitRow, 0, 9);
    auto *waitText = muted(
        QStringLiteral("已邀请 %1 帮忙。对方发起申请后，请核对设备并确认本次权限。")
            .arg(inviteAwaitingPeerName_),
        12);
    waitText->setWordWrap(true);
    waitText->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
    waitL->addWidget(waitText, 1);
    auto *cancelInvite = ghostBtn(QStringLiteral("取消邀请"));
    connect(cancelInvite, &QPushButton::clicked, this, [this] {
      remoteLog(QStringLiteral("已取消邀请 %1 控制我的屏幕"
                               "(已发出的邀请消息无法撤回)")
                    .arg(inviteAwaitingPeerName_));
      inviteAwaitingPeerId_.clear();
      inviteAwaitingPeerName_.clear();
      refreshAll();
      showPage(4);
      hint(QStringLiteral("邀请已取消(已发出的消息无法撤回)"));
    });
    waitL->addWidget(cancelInvite);
    ssl->addWidget(waitRow);
  }
  // 被控采集诊断常驻协助页:投递/失败帧数与最近失败原因,
  // 不打开被控窗也能判断画面到底有没有送到对方。
  if (screenCapture_->isCapturing() ||
      (remoteState_ == RemoteState::Active &&
       remoteRole_ == QStringLiteral("host"))) {
    auto *cap = muted(
        screenCapture_->status().isEmpty()
            ? QStringLiteral("屏幕采集未启动:会话已建立但采集未运行,"
                             "请断开后重新接受协助")
            : screenCapture_->status(),
        12);
    cap->setWordWrap(true);
    ssl->addWidget(cap);
  }
  session->setVisible(remoteState_ != RemoteState::Idle ||
                      !inviteAwaitingPeerId_.isEmpty() || screenCapture_->isCapturing());
  dl->insertWidget(0, session);

  // 公网临时协助(remote.public* 真 facade):ID + 一次性验证码,
  // 对方无需配对即可申请;默认关,开启需中转已配置。
  auto *pub = card();
  if (publicRemote_.value("codeIssued").toBool() ||
      publicRemote_.value("hostState").toString(QStringLiteral("idle")) != QStringLiteral("idle") ||
      publicRemote_.value("controllerState").toString(QStringLiteral("idle")) == QStringLiteral("active"))
    assistTemporaryExpanded_ = true;
  auto *pbl = fold(pub, QStringLiteral("临时连接 · 一次性验证码"), &assistTemporaryExpanded_);
  pbl->addWidget(muted(
      QStringLiteral("临时连接支持验证和授权，暂不传输实时画面。需要看屏时请先配对设备。"),
      12));
  const QString publicId = publicRemote_.value("publicId").toString();
  const QString hostState =
      publicRemote_.value("hostState").toString(QStringLiteral("idle"));
  if (demoMode_) {
    pbl->addWidget(muted(QStringLiteral("演示模式不开启公网协助"), 12));
  } else if (publicId.isEmpty()) {
    auto *enable = primaryBtn(QStringLiteral("开启临时协助"));
    enable->setEnabled(realMode());
    connect(enable, &QPushButton::clicked, this, [this] {
      QString err;
      const QJsonObject out = engine_->call(
          QStringLiteral("remote.publicEnable"),
          QJsonObject{{"requireClickConfirm", true},
                      {"permissions",
                       QJsonObject{{"view", true},
                                   {"input", permInput_},
                                   {"clipboard", permClipboard_},
                                   {"file", permFile_}}}},
          &err);
      if (!err.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("公网临时协助"),
                             QStringLiteral("开启失败:%1").arg(err));
        return;
      }
      publicCode_ = out.value("code").toString();
      refreshAll();
      showPage(4);
      hint(QStringLiteral("临时协助已开启,把 ID 与验证码告诉对方"));
    });
    pbl->addWidget(enable, 0, Qt::AlignLeft);
    if (!realMode())
      pbl->addWidget(muted(QStringLiteral("内核未连接,无法开启"), 11));
  } else {
    pbl->addWidget(kvRow(QStringLiteral("协助 ID"), publicId));
    pbl->addWidget(kvRow(
        QStringLiteral("中转别名"),
        publicRemote_.value("aliasConnected").toBool()
            ? QStringLiteral("已连接")
            : QStringLiteral("未连接(检查中转配置)")));
    if (!publicCode_.isEmpty())
      pbl->addWidget(kvRow(QStringLiteral("一次性验证码"), publicCode_));
    else if (publicRemote_.value("codeIssued").toBool())
      pbl->addWidget(kvRow(QStringLiteral("一次性验证码"),
                           QStringLiteral("已签发(点刷新验证码重新签发)")));
    pbl->addWidget(kvRow(
        QStringLiteral("状态"),
        hostState == QStringLiteral("waiting")  ? QStringLiteral("等待对方申请")
        : hostState == QStringLiteral("incoming")
            ? QStringLiteral("有申请待你确认")
        : hostState == QStringLiteral("active") ? QStringLiteral("协助进行中")
                                                : QStringLiteral("已开启")));
    auto *ops = new QWidget;
    auto *ol = hbox(ops, 0, 9);
    auto *refreshCode = ghostBtn(QStringLiteral("刷新验证码"));
    connect(refreshCode, &QPushButton::clicked, this, [this] {
      QString err;
      const QJsonObject out =
          engine_->call(QStringLiteral("remote.publicIssueCode"), {}, &err);
      if (!err.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("公网临时协助"),
                             QStringLiteral("签发验证码失败:%1").arg(err));
        return;
      }
      publicCode_ = out.value("code").toString();
      refreshAll();
      showPage(4);
    });
    ol->addWidget(refreshCode);
    if (hostState == QStringLiteral("incoming")) {
      auto *accept = primaryBtn(QStringLiteral("接受申请"));
      auto *reject = ghostBtn(QStringLiteral("拒绝"));
      connect(accept, &QPushButton::clicked, this, [this] {
        QString err;
        engine_->call(
            QStringLiteral("remote.publicRespond"),
            QJsonObject{{"accept", true},
                        {"permissions",
                         QJsonObject{{"view", true},
                                     {"input", permInput_},
                                     {"clipboard", permClipboard_},
                                     {"file", permFile_}}}},
            &err);
        hint(err.isEmpty() ? QStringLiteral("已接受临时协助申请")
                           : QStringLiteral("接受失败:%1").arg(err));
        refreshAll();
        showPage(4);
      });
      connect(reject, &QPushButton::clicked, this, [this] {
        QString err;
        engine_->call(QStringLiteral("remote.publicRespond"),
                      QJsonObject{{"accept", false}}, &err);
        hint(err.isEmpty() ? QStringLiteral("已拒绝临时协助申请")
                           : QStringLiteral("拒绝失败:%1").arg(err));
        refreshAll();
        showPage(4);
      });
      ol->addWidget(accept);
      ol->addWidget(reject);
    }
    if (hostState == QStringLiteral("active")) {
      auto *endPub = ghostBtn(QStringLiteral("结束协助"));
      connect(endPub, &QPushButton::clicked, this, [this] {
        QString err;
        engine_->call(QStringLiteral("remote.publicEnd"), {}, &err);
        hint(err.isEmpty() ? QStringLiteral("临时协助已结束")
                           : QStringLiteral("结束失败:%1").arg(err));
        refreshAll();
        showPage(4);
      });
      ol->addWidget(endPub);
    }
    auto *disable = ghostBtn(QStringLiteral("关闭临时协助"));
    connect(disable, &QPushButton::clicked, this, [this] {
      QString err;
      engine_->call(QStringLiteral("remote.publicDisable"), {}, &err);
      if (!err.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("公网临时协助"),
                             QStringLiteral("关闭失败:%1").arg(err));
        return;
      }
      publicCode_.clear();
      refreshAll();
      showPage(4);
      hint(QStringLiteral("临时协助已关闭"));
    });
    ol->addWidget(disable);
    ol->addStretch();
    pbl->addWidget(ops);
  }
  // 我申请别人的临时协助:输入对方 ID + 验证码。
  if (!demoMode_) {
    auto *reqRow = new QWidget;
    auto *rql2 = hbox(reqRow, 0, 9);
    auto *idInput = new QLineEdit;
    idInput->setPlaceholderText(QStringLiteral("对方协助 ID"));
    auto *codeInput = new QLineEdit;
    codeInput->setPlaceholderText(QStringLiteral("一次性验证码"));
    codeInput->setFixedWidth(150);
    auto *request = ghostBtn(QStringLiteral("申请协助"));
    request->setEnabled(realMode());
    connect(request, &QPushButton::clicked, this,
            [this, idInput, codeInput] {
              const QString targetId = idInput->text().trimmed();
              const QString code = codeInput->text().trimmed();
              if (targetId.isEmpty() || code.isEmpty()) {
                hint(QStringLiteral("填对方协助 ID 和验证码再申请"));
                return;
              }
              QString err;
              engine_->call(
                  QStringLiteral("remote.publicRequest"),
                  QJsonObject{{"deviceId", targetId},
                              {"code", code},
                              {"permissions",
                               QJsonObject{{"view", true},
                                           {"input", true},
                                           {"clipboard", true},
                                           {"file", true}}}},
                  &err);
              hint(err.isEmpty()
                       ? QStringLiteral("临时协助申请已发出,等待对方确认")
                       : QStringLiteral("申请失败:%1").arg(err));
              if (err.isEmpty()) {
                refreshAll();
                showPage(4);
              }
            });
    rql2->addWidget(idInput, 1);
    rql2->addWidget(codeInput);
    rql2->addWidget(request);
    pbl->addWidget(reqRow);
  }
  dl->addWidget(pub);

  // 状态日志:每次发起/授权/断开/键鼠失败都留痕,跨刷新保留。
  auto *logCard = card();
  auto *lgl = fold(logCard, QStringLiteral("协助记录"), &assistLogExpanded_);
  for (const QString &line : remoteLog_) {
    auto *l = muted(line, 12);
    l->setTextFormat(Qt::PlainText);
    l->setWordWrap(true);
    l->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
    lgl->addWidget(l);
  }
  logCard->setVisible(!remoteLog_.isEmpty());
  dl->addWidget(logCard);
  dl->addStretch();

  lay->addWidget(scrollWrap(detailHost), 1);
  return page;
}

// ---------------------------------------------------------------- 远控信令
// 现状:llcore facade 已暴露 remote.*,transport 模式信令经
// 中转加密通道真路由(未配置/未连接中转时排队,如实标注)。
// 壳真调用 remote.request/respond/end/sendInput,内核返回
// 错误就如实进日志+提示,绝不假装已发出;事件经
// engine.pollEvents 的 module=remote 回来(见 pollEvents)。
// 画面媒体:被控截屏经 WebRTC 上行(Windows MF H264/
// Linux VP8),主控 WebRTC 解码显示;无 JPEG 回退。
void MainWindow::remoteLog(const QString &text) {
  remoteLog_.push_back(
      QStringLiteral("%1  %2")
          .arg(QDateTime::currentDateTime().toString(QStringLiteral("HH:mm:ss")),
               text));
  while (remoteLog_.size() > 50)
    remoteLog_.removeFirst();
}

namespace {
QJsonObject remotePermissions(bool input, bool clipboard, bool file) {
  return QJsonObject{{"view", true},
                     {"input", input},
                     {"clipboard", clipboard},
                     {"file", file}};
}
const char *kRemoteFacadeMissing =
    "remote 信令调用失败,信令未发出";
} // namespace

void MainWindow::loadTrustedAccess() {
  trustedAccess_ = {};
  trustedLoadFailed_ = false;
  if (demoMode_ || !engine_->isOpen()) return;
  QString err;
  trustedAccess_ = engine_->call(QStringLiteral("remote.trustedAccess"), {{"action", "load"}}, &err);
  trustedLoadFailed_ = !err.isEmpty();
}

void MainWindow::revokeTrustedAccess() {
  QString err;
  const auto result = engine_->call(QStringLiteral("remote.trustedAccess"), {{"action", "clear"}}, &err);
  if (!err.isEmpty()) {
    hint(QStringLiteral("撤销未保存，请重试 · %1").arg(err));
    return;
  }
  trustedAccess_ = result;
  trustedLoadFailed_ = false;
  syncCallRemoteState();
  refreshAll();
  hint(QStringLiteral("已撤销本机密钥访问"));
}

void MainWindow::configureTrustedAccess(Device d) {
  QDialog form(this);
  form.setWindowTitle(QStringLiteral("允许通过密钥访问本机"));
  form.setFixedWidth(414);
  auto *layout = new QVBoxLayout(&form);
  layout->setContentsMargins(22, 20, 22, 20);
  layout->setSpacing(14);
  auto *device = label(d.name + QStringLiteral(" · ") + d.deviceId.right(6), 17, QFont::DemiBold);
  device->setTextFormat(Qt::PlainText);
  device->setWordWrap(true);
  layout->addWidget(device);
  auto *note = muted(QStringLiteral("此设备持有密钥即可直接查看本机屏幕。保存后会替换旧授权，重启应用后仍有效。请使用独立的随机密钥。"));
  note->setWordWrap(true);
  layout->addWidget(note);
  QLineEdit key, confirm;
  for (auto *edit : {&key, &confirm}) {
    edit->setEchoMode(QLineEdit::Password);
    layout->addWidget(edit);
  }
  key.setPlaceholderText(QStringLiteral("新密钥，至少 12 个字符"));
  confirm.setPlaceholderText(QStringLiteral("再次输入密钥"));
  QCheckBox input(QStringLiteral("允许操作鼠标和键盘")), clip(QStringLiteral("共享剪贴板")),
            files(QStringLiteral("传输文件"));
  for (auto *box : {&input, &clip, &files}) layout->addWidget(box);
  auto *buttons = new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel);
  auto *enable = buttons->button(QDialogButtonBox::Ok);
  enable->setText(QStringLiteral("授权此设备"));
  enable->setEnabled(false);
  buttons->button(QDialogButtonBox::Cancel)->setText(QStringLiteral("取消"));
  for (auto *edit : {&key, &confirm})
    connect(edit, &QLineEdit::textChanged, &form, [&] {
      enable->setEnabled(key.text().trimmed().toUcs4().size() >= 12 &&
          key.text().toUtf8().size() <= 256 && key.text() == confirm.text());
    });
  layout->addWidget(buttons);
  connect(buttons, &QDialogButtonBox::accepted, &form, &QDialog::accept);
  connect(buttons, &QDialogButtonBox::rejected, &form, &QDialog::reject);
  if (!form.exec() || !realMode() || remoteState_ != RemoteState::Idle) return;
  QString err;
  const auto result = engine_->call(QStringLiteral("remote.trustedAccess"),
      {{"action", "set"}, {"peerId", d.deviceId}, {"password", key.text()},
       {"permissions", remotePermissions(input.isChecked(), clip.isChecked(), files.isChecked())}}, &err);
  if (!err.isEmpty()) {
    hint(QStringLiteral("密钥未保存 · %1").arg(err));
    return;
  }
  trustedAccess_ = result;
  trustedLoadFailed_ = false;
  refreshAll();
  hint(QStringLiteral("已允许 %1 通过密钥连接").arg(d.name));
}

void MainWindow::remoteRequest(Device d, bool viewOnly) {
  if (!realMode()) {
    hint(QStringLiteral("内核未连接,无法请求控制"));
    return;
  }
  if (remoteState_ != RemoteState::Idle) {
    hint(QStringLiteral("已有协助会话进行中,先断开再请求控制"));
    return;
  }
  QDialog form(this);
  form.setWindowTitle(QStringLiteral("申请连接 · %1").arg(d.name));
  form.setMinimumWidth(340);
  auto *layout = new QVBoxLayout(&form);
  layout->setSpacing(12);
  layout->addWidget(label(QStringLiteral("查看屏幕"), 17, QFont::DemiBold));
  QCheckBox input(QStringLiteral("操作设备")), clip(QStringLiteral("共享剪贴板")),
            files(QStringLiteral("传输文件"));
  input.setChecked(!viewOnly && !d.viewOnly());
  if (!d.viewOnly()) {
    for (auto *box : {&input, &clip, &files}) layout->addWidget(box);
  }
  QLineEdit key;
  key.setEchoMode(QLineEdit::Password);
  key.setPlaceholderText(QStringLiteral("预授权密钥（留空由对方确认）"));
  if (!d.viewOnly() && d.platform.compare("android", Qt::CaseInsensitive) != 0)
    layout->addWidget(&key);
  auto *buttons = new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel);
  buttons->button(QDialogButtonBox::Ok)->setText(QStringLiteral("连接"));
  buttons->button(QDialogButtonBox::Cancel)->setText(QStringLiteral("取消"));
  connect(buttons, &QDialogButtonBox::accepted, &form, &QDialog::accept);
  connect(buttons, &QDialogButtonBox::rejected, &form, &QDialog::reject);
  layout->addWidget(buttons);
  if (!form.exec() || !realMode() || remoteState_ != RemoteState::Idle) return;
  viewOnly = !input.isChecked();
  QJsonObject params{{"peerId", d.deviceId}, {"reason", QStringLiteral("申请共享屏幕")},
                     {"permissions", remotePermissions(!viewOnly, clip.isChecked(), files.isChecked())}};
  if (!key.text().isEmpty()) {
    params.insert("mode", "unattended");
    params.insert("password", key.text());
    key.clear();
  }
  sendRemoteRequest(d, params);
}

void MainWindow::sendRemoteRequest(Device d, const QJsonObject &params) {
  if (!realMode() || remoteState_ != RemoteState::Idle) return;
  const bool viewOnly = !params.value("permissions").toObject().value("input").toBool();
  const bool trusted = params.value("mode").toString() == QStringLiteral("unattended");
  setProperty("verifyingAccessKey", trusted);
  assistTargetId_ = d.deviceId;
  remotePeerId_ = d.deviceId;
  remotePeerName_ = d.name;
  remoteInputErrorLogged_ = false;
  const QString action = viewOnly ? QStringLiteral("查看屏幕") : QStringLiteral("操作设备");
  remoteLog(QStringLiteral("向 %1 申请%2").arg(d.name, action));
  QString err;
  const auto outcome = engine_->call(QStringLiteral("remote.request"), params, &err);
  if (!err.isEmpty()) {
    remoteState_ = RemoteState::Idle;
    remoteLog(QStringLiteral("请求控制失败:%1;%2")
                  .arg(err, QString::fromUtf8(kRemoteFacadeMissing)));
    refreshAll();
    showPage(4);
    hint(QStringLiteral("请求控制未发出:%1(%2)")
             .arg(err, QString::fromUtf8(kRemoteFacadeMissing)));
    return;
  }
  grantedInput_ = grantedClipboard_ = grantedFile_ = false;
  webrtcRemoteFrame_ = {};
  remoteState_ = RemoteState::Requesting;
  remoteRole_ = QStringLiteral("controller");
  const bool routed = outcome.value("transportRouted").toBool(true);
  remoteLog(!routed ? QStringLiteral("中转未连接，申请暂时排队")
                    : trusted ? QStringLiteral("正在验证预授权密钥") : QStringLiteral("申请已发出，等待对方确认"));
  refreshAll();
  showPage(4);
  showRemoteWindow();
  hint(!routed ? QStringLiteral("中转未连接，申请暂时排队")
               : trusted ? QStringLiteral("正在验证预授权密钥")
               : QStringLiteral("已向 %1 申请%2，等待对方确认").arg(d.name, action));
}

void MainWindow::remoteInviteControl(const Device &d) {
  if (!realMode()) {
    hint(QStringLiteral("内核未连接,无法邀请控制"));
    return;
  }
  if (remoteState_ != RemoteState::Idle) {
    hint(QStringLiteral("已有协助会话进行中,先断开再邀请控制"));
    return;
  }
  const QString text = QStringLiteral(
      "【LittleLaw 远程协助邀请】请在协助页选择我的设备，申请查看或操作我的屏幕。"
      "等我确认本次权限后即可连接。");
  QString err;
  const QJsonObject outcome = engine_->call(
      QStringLiteral("sync.sendText"),
      QJsonObject{{"peerId", d.deviceId}, {"text", text}}, &err);
  if (!err.isEmpty()) {
    remoteLog(QStringLiteral("邀请控制失败:邀请消息未发出:%1").arg(err));
    hint(QStringLiteral("邀请控制未发出:%1").arg(err));
    return;
  }
  inviteAwaitingPeerId_ = d.deviceId;
  inviteAwaitingPeerName_ = d.name;
  assistTargetId_ = d.deviceId;
  const QString link = outcome.value("linkKind").toString();
  const qint64 state = outcome.value("message")
                           .toObject()
                           .value("sendState")
                           .toVariant()
                           .toLongLong();
  remoteLog(QStringLiteral("邀请控制:已邀请 %1 操作我的屏幕(%2),"
                           "等待对方发起请求控制")
                .arg(d.name,
                     d.online ? QStringLiteral("在线")
                              : QStringLiteral("离线,邀请消息排队补投")));
  refreshAll();
  showPage(4);
  hint(link == QStringLiteral("direct") ||
               link == QStringLiteral("mailbox")
           ? QStringLiteral("已邀请 %1 控制我的屏幕,等待对方发起请求")
                 .arg(d.name)
       : state == 3
           ? QStringLiteral("%1 离线,邀请已排队,上线后送达").arg(d.name)
           : QStringLiteral("已邀请 %1 控制我的屏幕").arg(d.name));
}

void MainWindow::remoteRespond(bool accept, const QString &requestKey,
                               bool input, bool clipboard, bool file) {
  const QString name = remotePeerName_;
  QString err;
  const auto result = engine_->call(QStringLiteral("remote.respond"),
                QJsonObject{{"peerId", remotePeerId_},
                            {"requestKey", requestKey},
                            {"accept", accept},
                            {"permissions", remotePermissions(input, clipboard, file)}},
                &err);
  if (!err.isEmpty()) {
    remoteLog(QStringLiteral("%1失败:%2;%3")
                  .arg(accept ? QStringLiteral("接受") : QStringLiteral("拒绝"),
                       err, QString::fromUtf8(kRemoteFacadeMissing)));
    remoteState_ = RemoteState::Idle;
    refreshAll();
    showPage(4);
    hint(QStringLiteral("授权回应未发出:%1").arg(err));
    return;
  }
  if (accept && !result.value("accepted").toBool()) {
    remoteState_ = RemoteState::Idle;
    syncCallRemoteState();
    hint(QStringLiteral("申请已失效，未开始共享"));
    return;
  }
  remoteState_ = accept ? RemoteState::Active : RemoteState::Idle;
  syncCallRemoteState();
  remoteLog(accept ? QStringLiteral("已接受 %1 的协助请求").arg(name)
                   : QStringLiteral("已拒绝 %1 的协助请求").arg(name));
  refreshAll();
  showPage(4);
}

void MainWindow::remoteEnd() {
  webrtc_->stopRemote(QStringLiteral("本机断开协助"));
  screenCapture_->stop();
  QString err;
  engine_->call(QStringLiteral("remote.end"),
                QJsonObject{{"peerId", remotePeerId_}}, &err);
  if (!err.isEmpty())
    remoteLog(QStringLiteral("断开信令未发出:%1;%2(本地状态已清)")
                  .arg(err, QString::fromUtf8(kRemoteFacadeMissing)));
  else
    remoteLog(QStringLiteral("已断开与 %1 的协助会话").arg(remotePeerName_));
  remoteState_ = RemoteState::Idle;
  remotePeerId_.clear();
  remotePeerName_.clear();
  inviteAwaitingPeerId_.clear();
  inviteAwaitingPeerName_.clear();
  refreshAll();
  showPage(4);
  hint(QStringLiteral("协助会话已结束"));
}

void MainWindow::remoteSendInput(const QJsonObject &event) {
  if (remoteState_ != RemoteState::Active) {
    hint(QStringLiteral("协助会话未建立,键鼠事件未发出"));
    return;
  }
  const bool clipboard = event.value("kind").toString() == QStringLiteral("clipboard");
  if (remoteRole_ != QStringLiteral("controller") ||
      !(clipboard ? grantedClipboard_ : grantedInput_)) return;
  // 输入优先 DataChannel,未连通/失败回退 sendInput。
  if (webrtc_->sendRemoteInput(event))
    return;
  QString err;
  engine_->call(QStringLiteral("remote.sendInput"),
                QJsonObject{{"peerId", remotePeerId_}, {"event", event}},
                &err);
  if (!err.isEmpty() && !remoteInputErrorLogged_) {
    remoteInputErrorLogged_ = true; // 只记一次,避免移动事件刷屏
    remoteLog(QStringLiteral("键鼠事件未发出:%1;%2")
                  .arg(err, QString::fromUtf8(kRemoteFacadeMissing)));
    hint(QStringLiteral("键鼠事件未发出:%1").arg(err));
  }
}

void MainWindow::injectRemoteInput(const QJsonObject &event) {
  if (event.isEmpty())
    return;
  const bool hostActive =
      remoteState_ == RemoteState::Active &&
      remoteRole_ == QStringLiteral("host");
  const QString kind = event.value(QStringLiteral("kind")).toString();
  if (kind == QStringLiteral("clipboard")) {
    if (!hostActive || !grantedClipboard_) {
      if (!remoteInputErrorLogged_) {
        remoteInputErrorLogged_ = true;
        remoteLog(QStringLiteral(
            "收到对方剪贴板,但本机未授予剪贴板权限,未同步"));
      }
      return;
    }
    QString text = event.value(QStringLiteral("text")).toString();
    if (text.isEmpty())
      text = QString::fromUtf8(QByteArray::fromBase64(
          event.value(QStringLiteral("dataBase64")).toString().toLatin1()));
    QApplication::clipboard()->setText(text);
    remoteLog(QStringLiteral("已同步对方剪贴板到本机"));
    return;
  }
  if (!hostActive || !grantedInput_) {
    if (!remoteInputErrorLogged_) {
      remoteInputErrorLogged_ = true;
      remoteLog(QStringLiteral(
          "收到对方操作事件,但本机未授予操作权限,未执行"));
    }
    return;
  }
  const QString error = injectRemoteInputEvent(event);
  if (!error.isEmpty() && !remoteInputErrorLogged_) {
    remoteInputErrorLogged_ = true;
    remoteLog(QStringLiteral("对方操作未执行:%1").arg(error));
    hint(QStringLiteral("对方操作未执行:%1").arg(error));
  }
}

bool MainWindow::eventFilter(QObject *watched, QEvent *event) {
  return QMainWindow::eventFilter(watched, event);
}

bool MainWindow::selftestRemoteRequest(const QString &deviceName) {
  showPage(4);
  for (const Device &d : devices_) {
    if (d.name == deviceName) {
      // Command-line smoke tests have no operator to dismiss a modal picker.
      sendRemoteRequest(d, {{"peerId", d.deviceId}, {"reason", QStringLiteral("申请查看屏幕")},
                            {"permissions", remotePermissions(false, false, false)}});
      return remoteState_ == RemoteState::Requesting;
    }
  }
  hint(QStringLiteral("自测远控:找不到设备 %1").arg(deviceName));
  return false;
}

// 中转 URL:校验 -> QSettings 持久化 -> 重启 transport。
// 重启失败也保留已存配置(下次启动生效),错误如实返回。
bool MainWindow::applyRendezvousUrl(const QString &rawUrl, QString *error) {
  const QString url = rawUrl.trimmed();
  const QString invalid = validateRendezvousUrl(url);
  if (!invalid.isEmpty()) {
    if (error)
      *error = invalid;
    hint(QStringLiteral("中转 URL 无效:%1").arg(invalid));
    return false;
  }
  QSettings settings;
  // 主动清空也要落盘空值+初始化标记,否则下次启动又被
  // 默认中转预填填回(与移动壳同口径)。
  settings.setValue(QLatin1String(kRendezvousSettingsKey), url);
  settings.setValue(QStringLiteral("rendezvous/initialized"), true);
  settings.sync();
  if (settings.status() != QSettings::NoError) {
    if (error)
      *error = QStringLiteral("配置保存失败(QSettings 状态 %1)")
                   .arg(int(settings.status()));
    return false;
  }
  if (demoMode_) {
    hint(QStringLiteral("中转 URL 已保存(演示模式不重启连接)"));
    refreshAll();
    showPage(5);
    return true;
  }
  if (url == engine_->rendezvousUrl() && engine_->isOpen()) {
    hint(url.isEmpty() ? QStringLiteral("中转未配置,无需重启")
                       : QStringLiteral("中转 URL 未变化,已在生效"));
    refreshAll();
    showPage(5);
    return true;
  }
  QString err;
  const bool ok = engine_->reopenWithRendezvous(url, &err);
  engine_->refreshInfo();
  loadTrustedAccess();
  refreshAll();
  showPage(5);
  if (!ok) {
    if (error)
      *error = QStringLiteral("配置已保存,但重启连接失败:%1;"
                              "重启应用后新配置生效")
                   .arg(err);
    hint(QStringLiteral("重启连接失败:%1(配置已保存)").arg(err));
    return false;
  }
  hint(url.isEmpty()
           ? QStringLiteral("已清除中转,连接已重启(仅局域网直连)")
           : QStringLiteral("中转 URL 已保存,连接已重启,正在连接 %1").arg(url));
  return true;
}

bool MainWindow::selftestRendezvous(const QString &url) {
  showPage(5);
  QString err;
  const bool ok = applyRendezvousUrl(url, &err);
  if (!ok)
    hint(err);
  return ok;
}

// ---------------------------------------------------------------- 设置
QWidget *MainWindow::buildSettings() {
  auto *page = new QWidget;
  auto *lay = hbox(page, 0, 0);
  QVBoxLayout *list = nullptr;
  lay->addWidget(middlePanel(QStringLiteral("设置"), QString(), &list));
  struct Cat { Icon icon; QString name, sub; };
  const Cat cats[] = {
      {Icon::Shield, QStringLiteral("身份与安全码"), QStringLiteral("证书锁定")},
      {Icon::Image, QStringLiteral("皮肤与外观"), QStringLiteral("薄荷汽水")},
      {Icon::Bell, QStringLiteral("通知"), QStringLiteral("消息 · 协助申请")},
      {Icon::Archive, QStringLiteral("备份与迁移"), QStringLiteral("加密备份")},
      {Icon::Key, QStringLiteral("本地 API"), QStringLiteral("机器人 · 自动化")},
  };
  QVector<ClickableFrame *> rows;
  for (int i = 0; i < 5; ++i) {
    auto *row = listRow(new IconWidget(cats[i].icon, 22), cats[i].name,
                        cats[i].sub);
    list->insertWidget(list->count() - 1, row);
    rows.push_back(row);
    connect(row, &ClickableFrame::clicked, this,
            [this, rows, i]() mutable {
              setSelectedRows(rows, i);
              // 分类行真定位到对应卡片(身份/皮肤/通知/备份/本地API)。
              const int cardIndex[] = {0, 2, 3, 3, 4};
              if (settingsScroll_ && cardIndex[i] < settingsCards_.size())
                settingsScroll_->ensureWidgetVisible(
                    settingsCards_[cardIndex[i]], 0, 12);
            });
  }
  setSelectedRows(rows, 0);

  auto *detailHost = new QWidget;
  auto *dl = vbox(detailHost, 26, 10);
  dl->setContentsMargins(28, 16, 28, 16);
  settingsCards_.clear();

  // 身份(真数据:engine.info)
  auto *identity = card();
  auto *il = vbox(identity, 20, 8);
  il->setContentsMargins(20, 14, 20, 14);
  il->addWidget(sectionTitle(QStringLiteral("身份与安全码")));
  if (engine_->isOpen()) {
    const QJsonObject info = engine_->info();
    il->addWidget(kvRow(QStringLiteral("设备名"),
                        info.value("deviceName").toString()));
    il->addWidget(kvRow(QStringLiteral("设备型号"),
                        info.value("deviceModel").toString()));
    il->addWidget(kvRow(QStringLiteral("设备 ID"),
                        info.value("deviceId").toString().left(18) +
                            QStringLiteral("…")));
    il->addWidget(kvRow(QStringLiteral("证书指纹"),
                        shortFingerprint(
                            info.value("fingerprint").toString())));
    il->addWidget(kvRow(QStringLiteral("数据目录"),
                        info.value("dataDir").toString()));
    il->addWidget(kvRow(
        QStringLiteral("文件保险库"),
        info.value("vaultEnabled").toBool()
            ? QStringLiteral("已开启(新接收文件加密存放)")
            : QStringLiteral("未开启(接收文件明文原名,可直接打开)")));
    {
      auto *row = new QWidget;
      auto *rowL = hbox(row, 0, 12);
      auto *texts = new QVBoxLayout;
      texts->setSpacing(1);
      texts->addWidget(label(QStringLiteral("接收文件加密存放"), 13,
                             QFont::Medium));
      texts->addWidget(muted(
          QStringLiteral("默认关;显式开启后新接收文件加密为 .llenc,"
                         "重启应用生效。旧加密文件可在文件详情"
                         "一键解密导出"),
          11));
      rowL->addLayout(texts, 1);
      auto *sw = new ToggleSwitch(
          QSettings()
              .value(QStringLiteral("vault/encryptFilesAtRest"), false)
              .toBool());
      toggles_.push_back(sw);
      connect(sw, &ToggleSwitch::toggled, this, [this](bool on) {
        QSettings().setValue(QStringLiteral("vault/encryptFilesAtRest"),
                             on);
        hint(on ? QStringLiteral("保险库已开启,重启应用后新接收文件"
                                 "将加密存放")
                : QStringLiteral("保险库已关闭,重启应用后接收文件"
                                 "以明文原名存放"));
      });
      rowL->addWidget(sw);
      il->addWidget(row);
    }
    il->addWidget(kvRow(QStringLiteral("内核 ABI"),
                        QStringLiteral("v%1").arg(engine_->abiVersion())));
    il->addWidget(kvRow(QStringLiteral("已配对设备"),
                        demoMode_ ? QStringLiteral("演示数据")
                                  : QStringLiteral("%1 台").arg(devices_.size())));
  } else {
    il->addWidget(muted(QStringLiteral("内核未连接:%1").arg(engineError_)));
  }
  il->addWidget(muted(QStringLiteral("身份私钥只存在本机,换机靠加密备份迁移"), 11));
  dl->addWidget(identity);
  settingsCards_.push_back(identity);

  // 中转服务器(rendezvous):QSettings 持久化,保存后重启
  // transport 使其生效;连接状态来自 engine.info。
  auto *rv = card();
  auto *rvl = vbox(rv, 20, 8);
  rvl->setContentsMargins(20, 14, 20, 14);
  rvl->addWidget(sectionTitle(QStringLiteral("中转服务器")));
  const QString activeUrl = engine_->rendezvousUrl();
  const QString savedUrl = activeUrl;
  const bool rvConnected =
      engine_->isOpen() &&
      engine_->info().value("rendezvousConnected").toBool();
  rvl->addWidget(kvRow(
      QStringLiteral("当前生效"),
      activeUrl.isEmpty() ? QStringLiteral("未配置(仅局域网直连)") : activeUrl));
  rvl->addWidget(kvRow(
      QStringLiteral("连接状态"),
      !engine_->isOpen() ? QStringLiteral("内核未连接")
      : activeUrl.isEmpty() ? QStringLiteral("未启用")
      : rvConnected         ? QStringLiteral("已连接")
                            : QStringLiteral("未连接(内核自动重连中)")));
  rendezvousInput_ = new QLineEdit;
  rendezvousInput_->setPlaceholderText(
      QStringLiteral("wss://relay.example.com:8443/ws(留空=不连中转)"));
  rendezvousInput_->setText(savedUrl);
  rvl->addWidget(rendezvousInput_);
  auto *rvOps = new QWidget;
  auto *rvOl = hbox(rvOps, 0, 9);
  auto *rvSave = primaryBtn(QStringLiteral("保存并重启连接"));
  auto *rvClear = ghostBtn(QStringLiteral("清除"));
  connect(rvSave, &QPushButton::clicked, this, [this] {
    QString err;
    if (!applyRendezvousUrl(rendezvousInput_->text(), &err))
      QMessageBox::warning(this, QStringLiteral("中转服务器"), err);
  });
  connect(rvClear, &QPushButton::clicked, this, [this] {
    QString err;
    if (!applyRendezvousUrl(QString(), &err))
      QMessageBox::warning(this, QStringLiteral("中转服务器"), err);
  });
  connect(rendezvousInput_, &QLineEdit::returnPressed, rvSave,
          &QPushButton::click);
  rvOl->addWidget(rvSave);
  rvOl->addWidget(rvClear);
  rvOl->addStretch();
  rvl->addWidget(rvOps);
  auto *rvNote = muted(
      QStringLiteral("异地设备经中转互通(信令+离线邮箱),局域网仍优先直连。"
                     "保存后重启内核连接(发现/会话短暂重建),配置存本机 "
                     "QSettings,下次启动自动生效。wss 用系统 CA 校验;"
                     "ws 为明文,只适合自建/内网中转。"),
      11);
  rvNote->setWordWrap(true);
  rvl->addWidget(rvNote);
  dl->addWidget(rv);
  settingsCards_.push_back(rv);

  // 皮肤:只染背景氛围
  auto *skinCard = card();
  auto *skl = vbox(skinCard, 20, 10);
  skl->setContentsMargins(20, 14, 20, 14);
  skl->addWidget(sectionTitle(QStringLiteral("皮肤")));
  skl->addWidget(muted(QStringLiteral("皮肤只染背景与我方气泡氛围,图标保持素净"), 12));
  auto *swatches = new QWidget;
  auto *swl = hbox(swatches, 0, 12);
  for (int i = 0; i < kSkinCount; ++i) {
    auto *tile = new ClickableFrame;
    tile->setObjectName(QStringLiteral("tile"));
    auto *tl = vbox(tile, 12, 8);
    auto *preview = new QWidget;
    preview->setFixedHeight(44);
    preview->setStyleSheet(
        QStringLiteral("background:qlineargradient(x1:0,y1:0,x2:1,y2:1,"
                       "stop:0 %1, stop:1 %2);border-radius:12px;")
            .arg(kSkins[i].washA.name(), kSkins[i].washB.name()));
    tl->addWidget(preview);
    auto *nameRow = new QWidget;
    auto *nrl = hbox(nameRow, 0, 6);
    nrl->addWidget(label(kSkins[i].name, 13, QFont::Medium));
    if (i == 0)
      nrl->addWidget(chip(QStringLiteral("默认"), QColor("#1e7a4c"),
                          QColor("#e2f2e7")));
    nrl->addStretch();
    tl->addWidget(nameRow);
    swl->addWidget(tile, 1);
    skinTiles_.push_back(tile);
    tile->setProperty("selected", i == skinIndex_);
    connect(tile, &ClickableFrame::clicked, this, [this, i] {
      applySkin(i);
      hint(QStringLiteral("已切换皮肤:%1").arg(kSkins[i].name));
    });
  }
  skl->addWidget(swatches);
  dl->addWidget(skinCard);
  settingsCards_.push_back(skinCard);

  // 通知 + 备份
  auto *cols = new QWidget;
  auto *colL = hbox(cols, 0, 12);
  colL->setAlignment(Qt::AlignTop);

  auto *notify = card();
  auto *nl = vbox(notify, 18, 10);
  nl->addWidget(sectionTitle(QStringLiteral("通知")));
  struct N { QString name, sub, key; bool fallback; };
  const N notifs[] = {
      {QStringLiteral("新消息"), QStringLiteral("私聊与群聊"),
       QStringLiteral("message"), true},
      {QStringLiteral("配对请求"), QStringLiteral("有人请求与你配对时提醒"),
       QStringLiteral("pair"), true},
      {QStringLiteral("协助申请"), QStringLiteral("有人请求查看/控制时提醒"),
       QStringLiteral("remote"), true},
      {QStringLiteral("传输完成"), QStringLiteral("大文件收发完成"),
       QStringLiteral("transfer"), false},
  };
  for (const auto &n : notifs) {
    auto *row = new QWidget;
    auto *rowL = hbox(row, 0, 12);
    auto *nt = new QVBoxLayout;
    nt->setSpacing(1);
    nt->addWidget(label(n.name, 13, QFont::Medium));
    nt->addWidget(muted(n.sub, 11));
    rowL->addLayout(nt, 1);
    auto *sw = new ToggleSwitch(notifEnabled(n.key, n.fallback));
    toggles_.push_back(sw);
    const QString key = n.key;
    connect(sw, &ToggleSwitch::toggled, this, [this, key](bool on) {
      QSettings().setValue(QStringLiteral("notifications/") + key, on);
      hint(on ? QStringLiteral("通知已开启(经系统托盘弹出)")
              : QStringLiteral("通知已关闭"));
    });
    rowL->addWidget(sw);
    nl->addWidget(row);
  }
  colL->addWidget(notify, 1);

  auto *backupCard = card();
  auto *bl = vbox(backupCard, 18, 10);
  bl->addWidget(sectionTitle(QStringLiteral("备份与迁移")));
  const QString lastBackup =
      QSettings().value(QStringLiteral("backup/lastAt")).toString();
  bl->addWidget(kvRow(QStringLiteral("上次备份"),
                      demoMode_ ? QStringLiteral("昨天 21:47(演示)")
                      : lastBackup.isEmpty()
                          ? QStringLiteral("暂无备份记录")
                          : lastBackup));
  bl->addWidget(kvRow(QStringLiteral("备份内容"),
                      QStringLiteral("身份 · 会话数据库")));
  bl->addWidget(muted(
      QStringLiteral("备份经口令加密(LLBK),与移动版同格式,换机导入即可恢复。"
                     "备份/恢复时连接短暂中断。"),
      11));
  auto *ops = new QWidget;
  auto *ol = hbox(ops, 0, 9);
  auto *now = primaryBtn(QStringLiteral("立即备份"));
  auto *imp = ghostBtn(QStringLiteral("导入备份"));
  connect(now, &QPushButton::clicked, this, [this] {
    if (demoMode_ || !engine_->isOpen()) {
      hint(demoMode_ ? QStringLiteral("演示模式不真备份")
                     : QStringLiteral("内核未连接,无法备份"));
      return;
    }
    bool ok = false;
    const QString passphrase = QInputDialog::getText(
        this, QStringLiteral("立即备份"),
        QStringLiteral("备份口令(至少 6 位,恢复时需要):"),
        QLineEdit::Password, QString(), &ok);
    if (!ok)
      return;
    if (passphrase.size() < 6) {
      QMessageBox::warning(this, QStringLiteral("立即备份"),
                           QStringLiteral("口令至少 6 位"));
      return;
    }
    const QString stamp =
        QDateTime::currentDateTime().toString(QStringLiteral("yyyyMMdd-HHmm"));
    const QString path = QFileDialog::getSaveFileName(
        this, QStringLiteral("保存备份"),
        QDir(QStandardPaths::writableLocation(
                 QStandardPaths::DocumentsLocation))
            .filePath(QStringLiteral("littlelaw-backup-%1.llbk").arg(stamp)),
        QStringLiteral("LittleLaw 备份 (*.llbk)"));
    if (path.isEmpty())
      return;
    // 停引擎再打包,保证 DB 文件一致;无论成败都重启。
    const QString dataDir = engine_->dataDir();
    engine_->close();
    QString err;
    const QByteArray zip = backup::packZip(dataDir, &err);
    QByteArray packed;
    if (!zip.isEmpty())
      packed = engine_->backupEncrypt(passphrase, zip, &err);
    QString reopenErr;
    const bool reopened = engine_->reopen(&reopenErr);
    loadTrustedAccess();
    if (packed.isEmpty()) {
      QMessageBox::warning(
          this, QStringLiteral("立即备份"),
          QStringLiteral("备份失败:%1%2")
              .arg(err, reopened ? QString()
                                 : QStringLiteral(";引擎重启也失败:%1")
                                       .arg(reopenErr)));
      refreshAll();
      showPage(5);
      return;
    }
    QFile out(path);
    if (!out.open(QIODevice::WriteOnly | QIODevice::Truncate) ||
        out.write(packed) != packed.size()) {
      QMessageBox::warning(this, QStringLiteral("立即备份"),
                           QStringLiteral("写备份文件失败:%1")
                               .arg(out.errorString()));
      refreshAll();
      showPage(5);
      return;
    }
    out.close();
    QSettings().setValue(
        QStringLiteral("backup/lastAt"),
        QDateTime::currentDateTime().toString(
            QStringLiteral("yyyy-MM-dd HH:mm")));
    refreshAll();
    showPage(5);
    hint(QStringLiteral("备份已保存到 %1").arg(path));
  });
  connect(imp, &QPushButton::clicked, this, [this] {
    if (demoMode_ || !engine_->isOpen()) {
      hint(demoMode_ ? QStringLiteral("演示模式不真恢复")
                     : QStringLiteral("内核未连接,无法恢复"));
      return;
    }
    const QString path = QFileDialog::getOpenFileName(
        this, QStringLiteral("导入备份"),
        QStandardPaths::writableLocation(QStandardPaths::DocumentsLocation),
        QStringLiteral("LittleLaw 备份 (*.llbk);;所有文件 (*)"));
    if (path.isEmpty())
      return;
    QFile in(path);
    if (!in.open(QIODevice::ReadOnly)) {
      QMessageBox::warning(this, QStringLiteral("导入备份"),
                           QStringLiteral("读备份文件失败:%1")
                               .arg(in.errorString()));
      return;
    }
    const QByteArray packed = in.readAll();
    bool ok = false;
    const QString passphrase = QInputDialog::getText(
        this, QStringLiteral("导入备份"), QStringLiteral("备份口令:"),
        QLineEdit::Password, QString(), &ok);
    if (!ok)
      return;
    QString err;
    const QByteArray zip = engine_->backupDecrypt(passphrase, packed, &err);
    if (zip.isEmpty()) {
      QMessageBox::warning(
          this, QStringLiteral("导入备份"),
          QStringLiteral("解密失败(口令错误或文件损坏):%1").arg(err));
      return;
    }
    const auto files = backup::unpackZip(zip, &err);
    if (files.isEmpty() || !backup::validate(files, &err)) {
      QMessageBox::warning(this, QStringLiteral("导入备份"),
                           QStringLiteral("备份校验失败:%1,未做任何修改")
                               .arg(err));
      return;
    }
    if (QMessageBox::question(
            this, QStringLiteral("导入备份"),
            QStringLiteral("恢复将覆盖本机身份与会话数据(现有文件先快照"
                           "到回滚目录)。继续?")) != QMessageBox::Yes)
      return;
    const QString dataDir = engine_->dataDir();
    engine_->close();
    const bool applied = backup::applyRestore(dataDir, files, &err);
    QString reopenErr;
    const bool reopened = engine_->reopen(&reopenErr);
    loadTrustedAccess();
    refreshAll();
    showPage(5);
    if (!applied) {
      QMessageBox::warning(
          this, QStringLiteral("导入备份"),
          QStringLiteral("恢复失败:%1%2")
              .arg(err, reopened ? QStringLiteral("(已回滚,引擎已重启)")
                                 : QStringLiteral(";引擎重启失败:%1")
                                       .arg(reopenErr)));
      return;
    }
    hint(reopened ? QStringLiteral("备份已恢复,身份与会话已切换")
                  : QStringLiteral("备份已恢复,但引擎重启失败:%1")
                        .arg(reopenErr));
  });
  ol->addWidget(now);
  ol->addWidget(imp);
  ol->addStretch();
  bl->addWidget(ops);
  colL->addWidget(backupCard, 1);

  dl->addWidget(cols);
  settingsCards_.push_back(cols);

  // 本地 API:内核尚无 localApi.* facade,如实说明,不放假开关。
  auto *localApi = card();
  auto *lal = vbox(localApi, 20, 8);
  lal->setContentsMargins(20, 14, 20, 14);
  lal->addWidget(sectionTitle(QStringLiteral("本地 API")));
  lal->addWidget(muted(
      QStringLiteral("本地 API / 机器人尚未接入:内核还没有 localApi.* "
                     "入口,此功能当前不可用。接入后将提供令牌管理与"
                     "开关,默认关闭、仅监听本机。"),
      12));
  dl->addWidget(localApi);
  settingsCards_.push_back(localApi);

  // 关于
  auto *about = card();
  auto *abl = vbox(about, 20, 8);
  abl->setContentsMargins(20, 14, 20, 14);
  abl->addWidget(sectionTitle(QStringLiteral("关于")));
#ifdef LL_APP_VERSION
  const QString appVersion = QStringLiteral(LL_APP_VERSION " (Qt 桌面壳)");
#else
  const QString appVersion = QStringLiteral("未知版本 (Qt 桌面壳)");
#endif
  abl->addWidget(kvRow(QStringLiteral("版本"), appVersion));
  abl->addWidget(kvRow(QStringLiteral("内核"),
                       QStringLiteral("Rust llcore · ABI v%1")
                           .arg(engine_->abiVersion())));
  abl->addWidget(muted(
      QStringLiteral("局域网优先 · 中继兜底 · 端到端加密,数据只存在你的设备上。"),
      11));
  dl->addWidget(about);

  dl->addStretch();
  auto *scroll = new QScrollArea;
  scroll->setWidgetResizable(true);
  scroll->setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
  scroll->setWidget(detailHost);
  detailHost->setAutoFillBackground(false);
  settingsScroll_ = scroll;
  lay->addWidget(scroll, 1);
  return page;
}
