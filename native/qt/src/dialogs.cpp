// 扫码配对与通话对话框(与 Android/Apple 壳同流程同约定)。
// 扫码:摄像头(Qt Multimedia 可选,构建时有才启用)+ 图片导入 +
// 粘贴配对码三路,LLQ3 分片收集重组,局域网码(LLT1.)/远程码
// (LLB.)自动识别;我的二维码:局域网/远程可切换(局域网同网
// 直连不走中转、2 分钟一次性;远程经中转、10 分钟分片轮播)。
// 通话:约定 call.* facade,内核未提供时如实报错。
#include "mainwindow.h"

#include <QApplication>
#include <QCheckBox>
#include <QComboBox>
#include <QDesktopServices>
#include <QFileInfo>
#include <QKeyEvent>
#include <QMouseEvent>
#include <QPainter>
#include <QScrollArea>
#include <QShortcut>
#include <QSet>
#include <QScreen>
#include <QStandardPaths>
#include <QSlider>
#include <QWheelEvent>
#include <QClipboard>
#include <QDateTime>
#include <QDialog>
#include <QFileDialog>
#include <QHBoxLayout>
#include <QCache>
#include <QImage>
#include <QImageReader>
#include <QMutex>
#include <QThreadPool>
#include <QJsonArray>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QNetworkInterface>
#include <QPlainTextEdit>
#include <QPointer>
#include <QPushButton>
#include <QTabWidget>
#include <QTimer>
#include <QVBoxLayout>

#include "qrcode.h"

#include <functional>
#include <memory>

#ifdef LL_HAVE_QT_MULTIMEDIA
#include <QCamera>
#include <QMediaCaptureSession>
#include <QMediaDevices>
#include <QVideoFrame>
#include <QVideoSink>
#include <QAudioOutput>
#include <QMediaPlayer>
#include <QVideoWidget>
#endif

namespace {

QStringList localIPv4Addresses() {
  QStringList lan, other;
  for (const QNetworkInterface &iface :
       QNetworkInterface::allInterfaces()) {
    const auto flags = iface.flags();
    if (!(flags & QNetworkInterface::IsUp) ||
        !(flags & QNetworkInterface::IsRunning) ||
        (flags & QNetworkInterface::IsLoopBack))
      continue;
    const QString name = iface.humanReadableName().toLower();
    const bool virtualNic =
        name.contains(QStringLiteral("vmware")) ||
        name.contains(QStringLiteral("virtualbox")) ||
        name.contains(QStringLiteral("hyper-v")) ||
        name.contains(QStringLiteral("vethernet")) ||
        name.contains(QStringLiteral("tailscale")) ||
        name.contains(QStringLiteral("wireguard")) ||
        name.contains(QStringLiteral("zerotier")) ||
        name.contains(QStringLiteral("docker")) ||
        name.contains(QStringLiteral("wsl")) ||
        name.contains(QStringLiteral("veth")) ||
        name.contains(QStringLiteral("tun")) ||
        name.contains(QStringLiteral("tap"));
    for (const QNetworkAddressEntry &entry : iface.addressEntries()) {
      const QHostAddress addr = entry.ip();
      if (addr.protocol() != QAbstractSocket::IPv4Protocol ||
          addr.isLoopback() || addr.isLinkLocal())
        continue;
      (virtualNic ? other : lan).push_back(addr.toString());
    }
  }
  lan.removeDuplicates();
  other.removeDuplicates();
  return lan + other;
}

// 组装 OOB 引导码(offer/answer),字段与移动壳一致。
QString makeOobBlob(Engine *engine, const QString &type,
                    const QString &token, QString *error) {
  const QJsonObject info =
      engine->call(QStringLiteral("pairing.myInfo"), {}, error)
          .value(QStringLiteral("info"))
          .toObject();
  if (info.isEmpty()) {
    if (error && error->isEmpty())
      *error = QStringLiteral("pairing.myInfo 未返回 info");
    return {};
  }
  const int port = info.value("port").toInt(47520);
  QJsonArray addresses;
  for (const QString &ip : localIPv4Addresses())
    addresses.append(QStringLiteral("%1:%2").arg(ip).arg(port));
  const QString relay = engine->rendezvousUrl();
  QJsonObject payload{
      {"type", type},
      {"deviceId", info.value("deviceId").toString()},
      {"deviceName", info.value("deviceName").toString()},
      {"platform", info.value("platform").toString()},
      {"fingerprint", info.value("certFingerprint").toString()},
      {"deviceModel", info.value("deviceModel").toString()},
      {"certDer", info.value("certDerBase64").toString()},
      {"token", token},
      {"sdp", QJsonValue::Null},
      {"candidates", QJsonArray()},
      {"rendezvousUrl",
       relay.isEmpty() ? QJsonValue::Null : QJsonValue(relay)},
      {"addresses", addresses},
      {"createdAtMs", QDateTime::currentMSecsSinceEpoch()},
  };
  return engine->oobEncode(payload, error);
}

struct ScanState {
  QString batch;
  int total = 0;
  QMap<int, QString> frames;
};

} // namespace

QStringList MainWindow::localLanAddresses() {
  QStringList out;
  int port = 47520;
  if (engine_->isOpen()) {
    QString err;
    const QJsonObject res = engine_->call(
        QStringLiteral("pairing.localAddresses"), {}, &err);
    port = res.value(QStringLiteral("grpcPort")).toInt(47520);
    for (const QJsonValue &v : res.value("addresses").toArray()) {
      const QString text = v.toString();
      if (!text.isEmpty() && !out.contains(text))
        out.push_back(text);
    }
  }
  for (const QString &ip : localIPv4Addresses()) {
    const QString text = QStringLiteral("%1:%2").arg(ip).arg(port);
    if (!out.contains(text))
      out.push_back(text);
  }
  return out;
}

void MainWindow::showScanPair(bool myCodeFirst) {
  if (demoMode_ || !engine_->isOpen()) {
    QMessageBox::information(
        this, QStringLiteral("扫码配对"),
        demoMode_ ? QStringLiteral("演示模式不真配对")
                  : QStringLiteral("内核未连接:%1").arg(engineError_));
    return;
  }
  auto *dialog = new QDialog(this);
  dialog->setAttribute(Qt::WA_DeleteOnClose);
  dialog->setWindowTitle(QStringLiteral("配对新设备"));
  dialog->resize(560, 640);
  auto *root = new QVBoxLayout(dialog);
  root->setContentsMargins(22, 18, 22, 18);
  root->setSpacing(12);
  auto *tabs = new QTabWidget;
  root->addWidget(tabs);

  auto *status = new QLabel;
  status->setWordWrap(true);
  root->addWidget(status);
  auto setStatus = [status](const QString &text) { status->setText(text); };

  // ---------- 扫一扫 / 粘贴 / 图片 / 手动 IP ----------
  auto *scanTab = new QWidget;
  auto *scanLay = new QVBoxLayout(scanTab);
  auto *preview = new QLabel;
  preview->setAlignment(Qt::AlignCenter);
  preview->setMinimumHeight(200);
  preview->setStyleSheet(
      QStringLiteral("background:rgba(29,43,39,0.06);border-radius:16px;"));
  scanLay->addWidget(preview);

  auto state = std::make_shared<ScanState>();
  // 处理一整份引导码(offer/answer),返回状态文案;answerBlob
  // 非空时界面展示应答码兜底。
  auto *answerQr = new QLabel;
  answerQr->setAlignment(Qt::AlignCenter);
  answerQr->hide();
  auto *answerCopy = new QPushButton(QStringLiteral("复制应答引导码"));
  answerCopy->hide();
  scanLay->addWidget(answerQr);
  scanLay->addWidget(answerCopy);

  std::function<void(const QString &)> handleBlob =
      [this, setStatus, answerQr, answerCopy](const QString &raw) {
        // base45 字母表含空格,只剥换行类空白,不 trim 空格。
        QString blob = raw;
        blob.remove(QLatin1Char('\r'))
            .remove(QLatin1Char('\n'))
            .remove(QLatin1Char('\t'));
        if (blob.isEmpty()) {
          setStatus(QStringLiteral("配对码为空"));
          return;
        }
        // 局域网码(LLT1.)直连对方 gRPC 配对,不经中转;
        // 远程引导码(LLB.)走下方 offer/answer 流程。
        if (blob.startsWith(QStringLiteral("LLT1."))) {
          QString lerr;
          const QJsonObject out = engine_->call(
              QStringLiteral("pairing.acceptLanPairCode"),
              QJsonObject{{"code", blob}}, &lerr);
          if (!lerr.isEmpty() || !out.value("accepted").toBool()) {
            setStatus(QStringLiteral("局域网配对失败:%1")
                          .arg(!lerr.isEmpty()
                                   ? lerr
                                   : out.value("message").toString()));
            return;
          }
          refreshAll();
          QString name = out.value("peerInfo")
                             .toObject()
                             .value("deviceName")
                             .toString();
          if (name.isEmpty())
            name = QStringLiteral("对方设备");
          setStatus(QStringLiteral("已通过局域网与「%1」配对成功"
                                   "(直连,未走中转)")
                        .arg(name));
          return;
        }
        QString err;
        const QJsonObject decoded = engine_->oobDecode(blob, &err);
        if (decoded.isEmpty()) {
          setStatus(QStringLiteral("引导码解析失败:%1").arg(err));
          return;
        }
        const QString type = decoded.value("type").toString();
        QString peerName = decoded.value("deviceName").toString();
        if (peerName.isEmpty())
          peerName = QStringLiteral("对方设备");
        if (type == QStringLiteral("answer")) {
          engine_->call(QStringLiteral("pairing.acceptRemoteAnswer"),
                        QJsonObject{{"blob", blob}}, &err);
          if (!err.isEmpty()) {
            setStatus(QStringLiteral("应答入账失败:%1").arg(err));
            return;
          }
          refreshAll();
          setStatus(QStringLiteral("已与「%1」配对成功").arg(peerName));
          return;
        }
        if (type != QStringLiteral("offer")) {
          setStatus(QStringLiteral("未知引导码类型:%1").arg(type));
          return;
        }
        engine_->call(QStringLiteral("pairing.acceptRemoteOffer"),
                      QJsonObject{{"blob", blob}}, &err);
        if (!err.isEmpty()) {
          setStatus(QStringLiteral("邀请入账失败:%1").arg(err));
          return;
        }
        refreshAll();
        const QString answer = makeOobBlob(
            engine_, QStringLiteral("answer"),
            decoded.value("token").toString(), &err);
        if (answer.isEmpty()) {
          setStatus(QStringLiteral("已配对,但应答码生成失败:%1;"
                                   "对方可能还未完成,请重试扫码")
                        .arg(err));
          return;
        }
        bool delivered = false;
        const QString offerRelay =
            decoded.value("rendezvousUrl").toString();
        const bool relayConnected =
            engine_->info().value("rendezvousConnected").toBool();
        const QString peerId = decoded.value("deviceId").toString();
        if (!offerRelay.isEmpty() &&
            offerRelay == engine_->rendezvousUrl() && relayConnected &&
            !peerId.isEmpty()) {
          QString rerr;
          engine_->call(QStringLiteral("rendezvous.sendPairAnswer"),
                        QJsonObject{{"to", peerId}, {"blob", answer}},
                        &rerr);
          delivered = rerr.isEmpty();
        }
        if (!delivered) {
          const QString fingerprint =
              decoded.value("fingerprint").toString();
          for (const QJsonValue &v :
               decoded.value("addresses").toArray()) {
            const QString address = v.toString();
            const int split = address.lastIndexOf(QLatin1Char(':'));
            if (split <= 0)
              continue;
            bool ok = false;
            const int port = address.mid(split + 1).toInt(&ok);
            if (!ok)
              continue;
            QString derr;
            engine_->call(
                QStringLiteral("pairing.deliverAnswerAt"),
                QJsonObject{{"host", address.left(split)},
                            {"port", port},
                            {"answerBlob", answer},
                            {"expectedFingerprint", fingerprint}},
                &derr);
            if (derr.isEmpty())
              delivered = true; // 已启动直连回传(异步,结果看状态栏)
          }
        }
        if (delivered) {
          setStatus(QStringLiteral(
                        "已与「%1」配对,应答已回传;若对方迟迟未完成,"
                        "让对方扫下方应答码")
                        .arg(peerName));
        } else {
          setStatus(QStringLiteral(
                        "已与「%1」配对,但应答未能自动回传,"
                        "请让对方扫下方应答二维码完成配对")
                        .arg(peerName));
        }
        // 应答码兜底展示(分片轮播)。
        QString splitErr;
        const QStringList frames = engine_->qrSplit(answer, &splitErr);
        if (!frames.isEmpty()) {
          auto index = std::make_shared<int>(0);
          auto showFrame = [answerQr, frames, index] {
            QString encErr;
            const QImage image =
                qr::encodeImage(frames[*index % frames.size()], 320, &encErr);
            if (!image.isNull())
              answerQr->setPixmap(QPixmap::fromImage(image));
          };
          showFrame();
          answerQr->show();
          auto *timer = new QTimer(answerQr);
          connect(timer, &QTimer::timeout, answerQr,
                  [index, showFrame] {
                    ++(*index);
                    showFrame();
                  });
          timer->start(1200);
          answerCopy->show();
          disconnect(answerCopy, nullptr, nullptr, nullptr);
          connect(answerCopy, &QPushButton::clicked, answerCopy,
                  [answer] {
                    QApplication::clipboard()->setText(answer);
                  });
        }
      };

  // 一帧文本(摄像头/图片/粘贴):分片收集或整码处理。
  std::function<void(const QString &)> handleText =
      [this, state, setStatus, handleBlob](const QString &raw) {
        QString text = raw;
        text.remove(QLatin1Char('\r'))
            .remove(QLatin1Char('\n'))
            .remove(QLatin1Char('\t'));
        if (text.isEmpty())
          return;
        QString err;
        const QJsonObject frame = engine_->qrParseFrame(text, &err);
        if (!err.isEmpty()) {
          setStatus(QStringLiteral("分片解析失败:%1").arg(err));
          return;
        }
        if (frame.isEmpty()) {
          handleBlob(text); // 整码
          return;
        }
        const QString batch = frame.value("batch").toString();
        const int total = frame.value("total").toInt();
        const int seq = frame.value("seq").toInt();
        if (state->batch != batch) {
          state->batch = batch;
          state->total = total;
          state->frames.clear();
        }
        state->frames.insert(seq, text);
        setStatus(QStringLiteral("已收集分片 %1/%2,继续扫下一帧…")
                      .arg(state->frames.size())
                      .arg(total));
        if (state->frames.size() >= total) {
          QStringList all;
          for (const QString &f : state->frames.values())
            all.push_back(f);
          QString rerr;
          const QString blob = engine_->qrReassemble(all, &rerr);
          state->frames.clear();
          state->batch.clear();
          if (blob.isEmpty()) {
            setStatus(QStringLiteral("分片重组失败:%1").arg(rerr));
            return;
          }
          handleBlob(blob);
        }
      };

#ifdef LL_HAVE_QT_MULTIMEDIA
  const QList<QCameraDevice> cameras = QMediaDevices::videoInputs();
  if (!cameras.isEmpty()) {
    auto *camera = new QCamera(cameras.first(), dialog);
    auto *session = new QMediaCaptureSession(dialog);
    auto *sink = new QVideoSink(dialog);
    session->setCamera(camera);
    session->setVideoSink(sink);
    auto lastDecode = std::make_shared<qint64>(0);
    connect(sink, &QVideoSink::videoFrameChanged, dialog,
            [preview, handleText, lastDecode](const QVideoFrame &frame) {
              const qint64 now = QDateTime::currentMSecsSinceEpoch();
              if (now - *lastDecode < 160)
                return;
              *lastDecode = now;
              const QImage image = frame.toImage();
              if (image.isNull())
                return;
              preview->setPixmap(QPixmap::fromImage(image).scaled(
                  preview->size(), Qt::KeepAspectRatio,
                  Qt::SmoothTransformation));
              QString err;
              const QString text = qr::decodeImage(image, &err);
              if (!text.isEmpty())
                handleText(text);
            });
    connect(camera, &QCamera::errorOccurred, dialog,
            [preview](QCamera::Error, const QString &errorString) {
              preview->setText(
                  QStringLiteral("摄像头打开失败:%1\n可用下方图片导入/粘贴兜底")
                      .arg(errorString));
            });
    camera->start();
    preview->setText(QStringLiteral("把对方二维码对准摄像头…"));
  } else {
    preview->setText(
        QStringLiteral("未检测到摄像头\n可用下方图片导入/粘贴引导码配对"));
  }
#else
  preview->setText(
      QStringLiteral("此构建未包含摄像头支持(Qt Multimedia)\n"
                     "可用下方图片导入/粘贴引导码配对"));
#endif

  auto *paste = new QPlainTextEdit;
  paste->setPlaceholderText(
      QStringLiteral("粘贴对方的配对码(局域网/远程均可,整码或 LLQ3 分片逐帧粘贴)"));
  paste->setMaximumHeight(80);
  scanLay->addWidget(paste);
  auto *scanOps = new QHBoxLayout;
  auto *handlePaste = new QPushButton(QStringLiteral("处理引导码"));
  connect(handlePaste, &QPushButton::clicked, dialog,
          [paste, handleText] { handleText(paste->toPlainText()); });
  auto *importImage = new QPushButton(QStringLiteral("导入二维码图片"));
  connect(importImage, &QPushButton::clicked, dialog,
          [this, setStatus, handleText] {
            const QString path = QFileDialog::getOpenFileName(
                this, QStringLiteral("导入二维码图片"), QString(),
                QStringLiteral("图片 (*.png *.jpg *.jpeg *.bmp *.webp)"));
            if (path.isEmpty())
              return;
            const QImage image(path);
            if (image.isNull()) {
              setStatus(QStringLiteral("图片读取失败:%1").arg(path));
              return;
            }
            QString err;
            const QString text = qr::decodeImage(image, &err);
            if (text.isEmpty()) {
              setStatus(QStringLiteral("图片二维码识别失败:%1").arg(err));
              return;
            }
            handleText(text);
          });
  scanOps->addWidget(handlePaste);
  scanOps->addWidget(importImage);
  scanOps->addStretch();
  scanLay->addLayout(scanOps);

  // 手动 IP 配对(局域网直连)
  auto *manualRow = new QHBoxLayout;
  auto *hostInput = new QLineEdit;
  hostInput->setPlaceholderText(QStringLiteral("对方 IP,如 192.168.1.23"));
  auto *portInput = new QLineEdit(QStringLiteral("47520"));
  portInput->setFixedWidth(80);
  auto *manualPair = new QPushButton(QStringLiteral("按 IP 配对"));
  connect(manualPair, &QPushButton::clicked, dialog,
          [this, hostInput, portInput, setStatus] {
            const QString host = hostInput->text().trimmed();
            const int port = portInput->text().trimmed().toInt();
            if (host.isEmpty() || port <= 0) {
              setStatus(QStringLiteral("填对方 IP 与端口(默认 47520)"));
              return;
            }
            QString probeErr;
            engine_->call(QStringLiteral("engine.probeDevice"),
                          QJsonObject{{"host", host}}, &probeErr);
            QString err;
            engine_->call(QStringLiteral("pairing.requestPair"),
                          QJsonObject{{"host", host}, {"port", port}}, &err);
            setStatus(err.isEmpty()
                          ? QStringLiteral("已向 %1:%2 发起配对,"
                                           "等对方确认安全码")
                                .arg(host)
                                .arg(port)
                          : QStringLiteral("发起配对失败:%1").arg(err));
          });
  manualRow->addWidget(hostInput, 1);
  manualRow->addWidget(portInput);
  manualRow->addWidget(manualPair);
  scanLay->addLayout(manualRow);
  scanLay->addStretch();
  tabs->addTab(scanTab, QStringLiteral("扫一扫"));

  // ---------- 我的二维码(局域网/远程可切换) ----------
  auto *myTab = new QWidget;
  auto *myLay = new QVBoxLayout(myTab);
  auto *kindRow = new QHBoxLayout;
  auto *lanBtn = new QPushButton(QStringLiteral("局域网"));
  auto *remoteBtn = new QPushButton(QStringLiteral("远程"));
  lanBtn->setCheckable(true);
  remoteBtn->setCheckable(true);
  lanBtn->setChecked(true); // 默认局域网:同网直连最快
  kindRow->addWidget(lanBtn);
  kindRow->addWidget(remoteBtn);
  kindRow->addStretch();
  myLay->addLayout(kindRow);
  const QStringList localAddrs = localLanAddresses();
  auto *localAddrLabel = new QLabel(
      localAddrs.isEmpty()
          ? QStringLiteral("本机局域网地址:未检测到(未连 Wi-Fi/局域网)")
          : QStringLiteral("本机局域网地址:%1")
                .arg(localAddrs.join(QStringLiteral("、"))));
  localAddrLabel->setWordWrap(true);
  localAddrLabel->setAlignment(Qt::AlignCenter);
  myLay->addWidget(localAddrLabel);
  auto *myQr = new QLabel;
  myQr->setAlignment(Qt::AlignCenter);
  myQr->setMinimumHeight(340);
  myLay->addWidget(myQr);
  auto *myInfo = new QLabel;
  myInfo->setWordWrap(true);
  myInfo->setAlignment(Qt::AlignCenter);
  myLay->addWidget(myInfo);
  auto myBlob = std::make_shared<QString>();
  auto myTimer = new QTimer(dialog);
  auto lanKind = std::make_shared<bool>(true);
  std::function<void()> regenerate = [this, myQr, myInfo, myBlob,
                                      myTimer, lanKind, setStatus] {
    myTimer->stop();
    disconnect(myTimer, nullptr, nullptr, nullptr);
    QString err;
    QString blob;
    if (*lanKind) {
      // 局域网码:壳枚举地址传入,端口内核补实际值(缺省 47520)。
      QJsonArray addresses;
      for (const QString &ip : localIPv4Addresses())
        addresses.append(ip);
      const QJsonObject out = engine_->call(
          QStringLiteral("pairing.makeLanPairCode"),
          QJsonObject{{"addresses", addresses}}, &err);
      blob = out.value(QStringLiteral("code")).toString();
      if (blob.isEmpty()) {
        myQr->setText(QStringLiteral("局域网二维码生成失败"));
        setStatus(QStringLiteral("生成局域网二维码失败:%1。"
                                 "不在同一网络时可切换到「远程」")
                      .arg(err.isEmpty()
                               ? QStringLiteral("内核未返回 code")
                               : err));
        return;
      }
      *myBlob = blob;
      QString encErr;
      const QImage image = qr::encodeImage(blob, 360, &encErr);
      if (!image.isNull())
        myQr->setPixmap(QPixmap::fromImage(image));
      QStringList addrs;
      for (const QJsonValue &v : out.value("addresses").toArray())
        addrs.push_back(v.toString());
      myInfo->setText(
          QStringLiteral("同一局域网内扫码直连配对,不走中转;"
                         "2 分钟内有效、只能用一次\n本机地址:%1")
              .arg(addrs.join(QStringLiteral("、"))));
      setStatus(QStringLiteral("局域网配对二维码已生成"));
      return;
    }
    const QString token =
        engine_->call(QStringLiteral("pairing.beginRemoteOffer"), {}, &err)
            .value(QStringLiteral("offerToken"))
            .toString();
    if (token.isEmpty()) {
      setStatus(QStringLiteral("生成邀请失败:%1").arg(
          err.isEmpty() ? QStringLiteral("内核未返回 offerToken") : err));
      return;
    }
    blob = makeOobBlob(engine_, QStringLiteral("offer"), token, &err);
    if (blob.isEmpty()) {
      setStatus(QStringLiteral("生成远程二维码失败:%1").arg(err));
      return;
    }
    *myBlob = blob;
    const QStringList frames = engine_->qrSplit(blob, &err);
    if (frames.isEmpty()) {
      setStatus(QStringLiteral("二维码分片失败:%1").arg(err));
      return;
    }
    auto index = std::make_shared<int>(0);
    auto showFrame = [myQr, myInfo, frames, index] {
      QString encErr;
      const QImage image =
          qr::encodeImage(frames[*index % frames.size()], 360, &encErr);
      if (!image.isNull())
        myQr->setPixmap(QPixmap::fromImage(image));
      myInfo->setText(
          QStringLiteral("不在同一网络时用:对方扫码后应答经中转回传"
                         " · 第 %1/%2 帧轮播(10 分钟有效)")
              .arg(*index % frames.size() + 1)
              .arg(frames.size()));
    };
    showFrame();
    connect(myTimer, &QTimer::timeout, myQr, [index, showFrame] {
      ++(*index);
      showFrame();
    });
    myTimer->start(1200);
    setStatus(QStringLiteral("远程配对二维码已生成"));
  };
  connect(lanBtn, &QPushButton::clicked, dialog,
          [lanBtn, remoteBtn, lanKind, regenerate] {
            *lanKind = true;
            lanBtn->setChecked(true);
            remoteBtn->setChecked(false);
            regenerate();
          });
  connect(remoteBtn, &QPushButton::clicked, dialog,
          [lanBtn, remoteBtn, lanKind, regenerate] {
            *lanKind = false;
            remoteBtn->setChecked(true);
            lanBtn->setChecked(false);
            regenerate();
          });
  auto *myOps = new QHBoxLayout;
  auto *regenBtn = new QPushButton(QStringLiteral("重新生成"));
  connect(regenBtn, &QPushButton::clicked, dialog, regenerate);
  auto *copyBtn = new QPushButton(QStringLiteral("复制配对码"));
  connect(copyBtn, &QPushButton::clicked, dialog, [myBlob, setStatus] {
    if (myBlob->isEmpty()) {
      setStatus(QStringLiteral("先生成二维码再复制"));
      return;
    }
    QApplication::clipboard()->setText(*myBlob);
    setStatus(QStringLiteral("配对码已复制,可发给对方粘贴配对"));
  });
  auto *cancelBtn = new QPushButton(QStringLiteral("撤销/取消"));
  connect(cancelBtn, &QPushButton::clicked, dialog,
          [this, myQr, myTimer, lanKind, setStatus] {
            QString err;
            engine_->call(*lanKind
                              ? QStringLiteral("pairing.revokeLanPairCode")
                              : QStringLiteral("pairing.cancelRemoteOffer"),
                          {}, &err);
            myTimer->stop();
            myQr->setText(QStringLiteral("二维码已撤销"));
            setStatus(err.isEmpty()
                          ? QStringLiteral("二维码已撤销,旧码失效")
                          : QStringLiteral("撤销失败:%1").arg(err));
          });
  myOps->addWidget(regenBtn);
  myOps->addWidget(copyBtn);
  myOps->addWidget(cancelBtn);
  myOps->addStretch();
  myLay->addLayout(myOps);
  myLay->addStretch();
  tabs->addTab(myTab, QStringLiteral("我的二维码"));
  // 关对话框撤销局域网码,不留活码。
  connect(dialog, &QDialog::finished, dialog, [this] {
    QString err;
    engine_->call(QStringLiteral("pairing.revokeLanPairCode"), {}, &err);
  });

  tabs->setCurrentIndex(myCodeFirst ? 1 : 0);
  if (myCodeFirst)
    regenerate();
  dialog->show();
}
// ----------------------------------------------------------------
// 通话/远控/媒体预览(非模态,不阻塞 pollEvents 轮询)
namespace {

QPushButton *dlgBtn(const QString &text, bool primary = false) {
  auto *b = new QPushButton(text);
  b->setObjectName(primary ? QStringLiteral("primary")
                           : QStringLiteral("ghost"));
  b->setCursor(Qt::PointingHandCursor);
  return b;
}

// 通话圆形按钮(iOS 通话界面):56px 圆 + 线性图标无底 +
// 下方小字说明;接听绿/挂断红/中性玻璃,颜色表状态不染皮肤。
QPushButton *callBtn(Icon icon, const QString &objectName,
                     const QString &tip, bool whiteIcon) {
  auto *b = new QPushButton;
  b->setObjectName(objectName);
  b->setFixedSize(56, 56);
  b->setIcon(makeIcon(icon,
                      whiteIcon ? QColor("#ffffff") : QColor("#43554f"),
                      24));
  b->setIconSize(QSize(24, 24));
  b->setToolTip(tip);
  b->setCursor(Qt::PointingHandCursor);
  softShadow(b, 18, 40, 4);
  return b;
}
QWidget *callOp(QPushButton *btn, const QString &text,
                QLabel **captionOut = nullptr) {
  auto *w = new QWidget;
  auto *l = new QVBoxLayout(w);
  l->setContentsMargins(0, 0, 0, 0);
  l->setSpacing(6);
  l->addWidget(btn, 0, Qt::AlignHCenter);
  auto *cap = muted(text, 11);
  cap->setAlignment(Qt::AlignCenter);
  l->addWidget(cap);
  if (captionOut)
    *captionOut = cap;
  return w;
}

QString callReasonText(const QString &reason) {
  if (reason.isEmpty() || reason == QStringLiteral("hangup") ||
      reason == QStringLiteral("ended") ||
      reason == QStringLiteral("normal"))
    return QStringLiteral("通话已结束");
  if (reason == QStringLiteral("rejected") ||
      reason == QStringLiteral("declined") ||
      reason == QStringLiteral("busy"))
    return QStringLiteral("对方拒绝了通话");
  if (reason == QStringLiteral("timeout") ||
      reason == QStringLiteral("noAnswer") ||
      reason == QStringLiteral("ringTimeout"))
    return QStringLiteral("对方未接听(响铃超时)");
  if (reason == QStringLiteral("cancelled") ||
      reason == QStringLiteral("canceled"))
    return QStringLiteral("通话已取消");
  if (reason == QStringLiteral("offline") ||
      reason == QStringLiteral("peerOffline") ||
      reason == QStringLiteral("undelivered"))
    return QStringLiteral("对方离线或信令未送达");
  if (reason == QStringLiteral("iceFailed") ||
      reason == QStringLiteral("connectionFailed") ||
      reason == QStringLiteral("failed"))
    return QStringLiteral("连接失败(网络/ICE)");
  return reason;
}

// 远控画布:letterbox 显示帧,键鼠坐标按画面矩形归一化。
class RemoteCanvas : public QWidget {
public:
  explicit RemoteCanvas(QWidget *parent = nullptr) : QWidget(parent) {
    setMinimumSize(320, 180);
    setFocusPolicy(Qt::StrongFocus);
    setMouseTracking(true);
    hover_.setSingleShot(true);
    connect(&hover_, &QTimer::timeout, this, [this] {
      if (inputEnabled && onInput && pressed_.isEmpty())
        onInput({{"kind", "pointerMove"}, {"x", last_.x()}, {"y", last_.y()}, {"button", 0}});
    });
    setStyleSheet(QStringLiteral("background:#101613;border-radius:16px;"));
  }
  std::function<void(const QJsonObject &)> onInput;
  bool inputEnabled = false;
  void releaseInput() {
    hover_.stop();
    if (!onInput) return;
    for (int button : pressed_)
      onInput({{"kind", "pointerUp"}, {"button", button}, {"x", last_.x()}, {"y", last_.y()}});
    pressed_.clear();
    for (int key : keys_)
      onInput({{"kind", "keyUp"}, {"key", key}, {"modifiers", 0}});
    keys_.clear();
  }
  void focusOutEvent(QFocusEvent *event) override {
    releaseInput();
    QWidget::focusOutEvent(event);
  }
  void setFrame(const QPixmap &pix) {
    frame_ = pix;
    update();
  }
  void setNote(const QString &note) {
    note_ = note;
    update();
  }
  QSize frameSize() const { return frame_.size(); }

protected:
  QRectF imageRect() const {
    if (frame_.isNull())
      return rect();
    const QSize scaled =
        frame_.size().scaled(size(), Qt::KeepAspectRatio);
    return QRectF((width() - scaled.width()) / 2.0,
                  (height() - scaled.height()) / 2.0, scaled.width(),
                  scaled.height());
  }
  bool normalize(const QPointF &pos, double *x, double *y) const {
    const QRectF r = imageRect();
    if (frame_.isNull() || r.isEmpty() || !r.contains(pos))
      return false;
    *x = (pos.x() - r.left()) / r.width();
    *y = (pos.y() - r.top()) / r.height();
    return true;
  }
  void paintEvent(QPaintEvent *) override {
    QPainter p(this);
    p.fillRect(rect(), QColor("#101613"));
    if (!frame_.isNull()) {
      p.drawPixmap(imageRect().toRect(), frame_);
    } else {
      p.setPen(Qt::white);
      p.drawText(rect().adjusted(24, 24, -24, -24),
                 Qt::AlignCenter | Qt::TextWordWrap,
                 note_.isEmpty() ? QStringLiteral("等待对方第一帧画面…")
                                 : note_);
    }
  }
  void sendPointer(const QString &kind, QMouseEvent *e) {
    double x = 0, y = 0;
    if (!inputEnabled || !onInput) return;
    const int button = int(e->button());
    const bool up = e->type() == QEvent::MouseButtonRelease;
    if (up && !pressed_.remove(button)) return;
    if (e->type() == QEvent::MouseMove && e->buttons() && pressed_.isEmpty()) return;
    if (normalize(e->position(), &x, &y)) {
      last_ = {x, y};
    } else if (up) {
      x = last_.x();
      y = last_.y();
    } else {
      return;
    }
    hover_.stop();
    if (kind == QStringLiteral("pointerDown")) pressed_.insert(button);
    onInput(QJsonObject{{"kind", kind},
                        {"x", x},
                        {"y", y},
                        {"button", int(e->button())},
                        {"modifiers", int(e->modifiers())}});
  }
  void mousePressEvent(QMouseEvent *e) override {
    setFocus();
    sendPointer(QStringLiteral("pointerDown"), e);
  }
  void mouseReleaseEvent(QMouseEvent *e) override {
    sendPointer(QStringLiteral("pointerUp"), e);
  }
  void mouseDoubleClickEvent(QMouseEvent *e) override { mousePressEvent(e); }
  void mouseMoveEvent(QMouseEvent *e) override {
    if (!inputEnabled || !onInput || frame_.isNull()) return;
    if (e->buttons() != Qt::NoButton) {
      sendPointer(QStringLiteral("pointerMove"), e);
      return;
    }
    // Collapse high frequency hover samples without losing the final location.
    double x, y;
    if (!normalize(e->position(), &x, &y)) { hover_.stop(); return; }
    last_ = {x, y};
    if (!hover_.isActive()) hover_.start(12);
  }
  void wheelEvent(QWheelEvent *e) override {
    double x = 0.5, y = 0.5;
    if (inputEnabled && onInput && normalize(e->position(), &x, &y))
      onInput(QJsonObject{{"kind", QStringLiteral("wheel")},
                          {"x", x},
                          {"y", y},
                          {"deltaX", e->angleDelta().x() / 120.0},
                          {"deltaY", e->angleDelta().y() / 120.0}});
  }
  void keyPressEvent(QKeyEvent *e) override { sendKey(e, true); }
  void keyReleaseEvent(QKeyEvent *e) override { sendKey(e, false); }
  void sendKey(QKeyEvent *e, bool down) {
    if (!inputEnabled || !onInput || frame_.isNull()) return;
    if (down) keys_.insert(e->key());
    else if (!keys_.remove(e->key())) return;
    onInput(QJsonObject{
          {"kind", down ? QStringLiteral("keyDown")
                        : QStringLiteral("keyUp")},
          {"key", e->key()},
          {"text", e->text()},
          {"modifiers", int(e->modifiers())}});
  }

private:
  QTimer hover_;
  QSet<int> pressed_, keys_;
  QPointF last_;
  QPixmap frame_;
  QString note_;
};

// 媒体预览画布:图片缩放(滚轮/双击)/拖动平移;未放大时
// 水平拖动切换上一张/下一张。
class MediaCanvas : public QWidget {
public:
  explicit MediaCanvas(QWidget *parent = nullptr) : QWidget(parent) {
    setFocusPolicy(Qt::StrongFocus);
    setStyleSheet(QStringLiteral("background:#000000;"));
  }
  std::function<void(int)> onSwipe; // -1 上一张 +1 下一张
  void setLoading() {
    pix_ = QPixmap();
    loading_ = true;
    update();
  }
  void setPixmap(const QPixmap &pix) {
    loading_ = false;
    pix_ = pix;
    scale_ = 1.0;
    offset_ = {};
    update();
  }
  void zoomBy(double factor) {
    scale_ = qBound(1.0, scale_ * factor, 8.0);
    if (scale_ <= 1.0)
      offset_ = {};
    update();
  }
  void resetZoom() {
    scale_ = 1.0;
    offset_ = {};
    update();
  }

protected:
  void paintEvent(QPaintEvent *) override {
    QPainter p(this);
    p.fillRect(rect(), Qt::black);
    if (pix_.isNull()) {
      p.setPen(Qt::white);
      p.drawText(rect(), Qt::AlignCenter,
                 loading_ ? QStringLiteral("图片加载中…")
                          : QStringLiteral("图片加载失败"));
      return;
    }
    const QSize fit = pix_.size().scaled(size(), Qt::KeepAspectRatio);
    const QSize shown(int(fit.width() * scale_), int(fit.height() * scale_));
    const QRect target((width() - shown.width()) / 2 + int(offset_.x()),
                       (height() - shown.height()) / 2 + int(offset_.y()),
                       shown.width(), shown.height());
    p.setRenderHint(QPainter::SmoothPixmapTransform);
    p.drawPixmap(target, pix_);
  }
  void wheelEvent(QWheelEvent *e) override {
    zoomBy(e->angleDelta().y() > 0 ? 1.15 : 1.0 / 1.15);
  }
  void mouseDoubleClickEvent(QMouseEvent *) override {
    if (scale_ > 1.0)
      resetZoom();
    else
      zoomBy(2.5);
  }
  void mousePressEvent(QMouseEvent *e) override {
    dragStart_ = e->position();
    offsetStart_ = offset_;
    dragging_ = true;
  }
  void mouseMoveEvent(QMouseEvent *e) override {
    if (!dragging_ || scale_ <= 1.0)
      return;
    offset_ = offsetStart_ + (e->position() - dragStart_);
    update();
  }
  void mouseReleaseEvent(QMouseEvent *e) override {
    if (!dragging_)
      return;
    dragging_ = false;
    const double dx = e->position().x() - dragStart_.x();
    if (scale_ <= 1.0 && qAbs(dx) > 60 && onSwipe)
      onSwipe(dx < 0 ? 1 : -1);
  }

private:
  QPixmap pix_;
  double scale_ = 1.0;
  QPointF offset_, dragStart_, offsetStart_;
  bool dragging_ = false;
  bool loading_ = false;
};

// 图片解码缓存:高清图左右切换不重复解码。QImage 跨线程
// 安全,按字节计费 LRU;解码在线程池,QImageReader
// setScaledSize 降采样到显示尺寸,不全尺寸进内存。
QCache<QString, QImage> &imageCache() {
  static QCache<QString, QImage> cache(128 * 1024 * 1024);
  return cache;
}
QMutex &imageCacheMutex() {
  static QMutex mutex;
  return mutex;
}
QString imageCacheKey(const QString &path, const QSize &maxSize) {
  const QFileInfo info(path);
  return QStringLiteral("%1|%2|%3|%4x%5")
      .arg(path)
      .arg(info.lastModified().toMSecsSinceEpoch())
      .arg(info.size())
      .arg(maxSize.width())
      .arg(maxSize.height());
}
QImage loadScaledImage(const QString &path, const QSize &maxSize) {
  const QString key = imageCacheKey(path, maxSize);
  {
    QMutexLocker lock(&imageCacheMutex());
    if (QImage *hit = imageCache().object(key))
      return *hit;
  }
  QImageReader reader(path);
  reader.setAutoTransform(true);
  const QSize orig = reader.size();
  if (orig.isValid() &&
      (orig.width() > maxSize.width() || orig.height() > maxSize.height()))
    reader.setScaledSize(orig.scaled(maxSize, Qt::KeepAspectRatio));
  QImage image = reader.read();
  if (!image.isNull()) {
    QMutexLocker lock(&imageCacheMutex());
    imageCache().insert(key, new QImage(image),
                        int(image.sizeInBytes()));
  }
  return image;
}
void preloadImage(const QString &path, const QSize &maxSize) {
  if (path.isEmpty() || path.endsWith(QStringLiteral(".llenc")))
    return;
  QThreadPool::globalInstance()->start(
      [path, maxSize] { loadScaledImage(path, maxSize); });
}

QString formatBytesQt(qint64 bytes) {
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

} // namespace

void MainWindow::showIncomingCall(const QString &peerId, bool video) {
  if (incomingCallDialog_ && incomingCallPeerId_ == peerId) {
    incomingCallDialog_->raise();
    incomingCallDialog_->activateWindow();
    return;
  }
  if (incomingCallDialog_)
    incomingCallDialog_->close();
  incomingCallPeerId_ = peerId;
  auto *dialog = new QDialog(this);
  incomingCallDialog_ = dialog;
  dialog->setAttribute(Qt::WA_DeleteOnClose);
  dialog->setWindowTitle(video ? QStringLiteral("视频来电")
                               : QStringLiteral("语音来电"));
  dialog->resize(380, 320);
  auto *lay = new QVBoxLayout(dialog);
  lay->setContentsMargins(28, 26, 28, 24);
  lay->setSpacing(10);
  QString routeText;
  for (const auto &d : devices_)
    if (d.deviceId == peerId)
      routeText = d.routeText();
  lay->addWidget(new Avatar(peerName(peerId), 68), 0, Qt::AlignHCenter);
  auto *title = label(peerName(peerId), 20, QFont::DemiBold);
  title->setAlignment(Qt::AlignCenter);
  title->setWordWrap(true);
  lay->addWidget(title);
  auto *sub = muted(video ? QStringLiteral("请求与你视频通话")
                          : QStringLiteral("请求与你语音通话"),
                    13);
  sub->setAlignment(Qt::AlignCenter);
  lay->addWidget(sub);
  if (!routeText.isEmpty()) {
    auto *route = muted(QStringLiteral("连接模式:%1").arg(routeText), 12);
    route->setAlignment(Qt::AlignCenter);
    lay->addWidget(route);
  }
  lay->addStretch();
  auto *ops = new QHBoxLayout;
  ops->setSpacing(36);
  auto *accept = callBtn(Icon::Phone, QStringLiteral("callGo"),
                         QStringLiteral("接听"), true);
  auto *reject = callBtn(Icon::Hangup, QStringLiteral("callStop"),
                         QStringLiteral("拒绝"), true);
  ops->addStretch();
  ops->addWidget(callOp(reject, QStringLiteral("拒绝")));
  ops->addWidget(callOp(accept, QStringLiteral("接听")));
  ops->addStretch();
  lay->addLayout(ops);
  auto responded = std::make_shared<bool>(false);
  connect(accept, &QPushButton::clicked, this,
          [this, dialog, peerId, responded] {
            *responded = true;
            QString err;
            const QJsonObject respondOut = engine_->call(
                QStringLiteral("call.respond"),
                QJsonObject{{"peerId", peerId}, {"accept", true}}, &err);
            if (err.isEmpty())
              webrtc_->handleCallOutcome(respondOut);
            if (!err.isEmpty()) {
              hint(QStringLiteral("接听未发出:%1").arg(err));
              *responded = false;
              return;
            }
            dialog->close();
            showCallDialog(peerId, peerName(peerId));
          });
  connect(reject, &QPushButton::clicked, this,
          [this, dialog, peerId, responded] {
            *responded = true;
            QString err;
            engine_->call(QStringLiteral("call.respond"),
                          QJsonObject{{"peerId", peerId}, {"accept", false}},
                          &err);
            if (!err.isEmpty())
              hint(QStringLiteral("拒绝未发出:%1").arg(err));
            dialog->close();
          });
  // 关窗等同拒绝,不让对方一直响铃无回应。
  connect(dialog, &QDialog::finished, this,
          [this, dialog, peerId, responded] {
            if (incomingCallDialog_ == dialog) {
              incomingCallDialog_ = nullptr;
              incomingCallPeerId_.clear();
            }
            if (!*responded && realMode()) {
              QString err;
              engine_->call(QStringLiteral("call.respond"),
                            QJsonObject{{"peerId", peerId},
                                        {"accept", false}},
                            &err);
            }
          });
  dialog->show();
  dialog->raise();
  dialog->activateWindow();
}

// --demo --screenshot also exercises the actual non-modal invitation layout.
void MainWindow::saveDemoInvite(const QString &path) {
  if (!demoMode_ || remoteInviteDialog_ || remoteState_ != RemoteState::Idle) return;
  showRemoteInvite({{"peerId", "demo"}, {"peerName", "MacBook Air"},
                    {"requestKey", "demo"}, {"safetyCode", "428 615"},
                    {"deadlineMs", QDateTime::currentMSecsSinceEpoch() + 60000},
                    {"requestedPermissions", QJsonObject{{"input", true}, {"clipboard", true},
                                                         {"file", true}}}});
  auto *preview = remoteInviteDialog_;
  remoteInviteDialog_ = nullptr;
  remoteState_ = RemoteState::Idle;
  preview->grab().save(path);
  preview->close();
}

void MainWindow::saveDemoSharing(const QString &path) {
  if (!demoMode_ || remoteWindow_ || remoteState_ != RemoteState::Idle) return;
  remoteState_ = RemoteState::Active;
  remotePeerName_ = QStringLiteral("iPhone · 演示");
  remoteRole_ = QStringLiteral("host");
  grantedInput_ = true;
  showRemoteWindow();
  remoteState_ = RemoteState::Idle;
  if (remoteWindow_) {
    remoteWindow_->grab().save(path);
    remoteWindow_->close();
  }
  grantedInput_ = false;
  remoteRole_.clear();
}

void MainWindow::showRemoteInvite(const QJsonObject &event) {
  const QString peerId = event.value("peerId").toString();
  const auto key = event.value("requestKey").toString();
  if (remoteInviteDialog_ && remoteInvitePeerId_ == peerId && remoteRequestKey_ == key)
    return;
  if (remoteInviteDialog_) {
    auto *old = remoteInviteDialog_;
    remoteInviteDialog_ = nullptr;
    old->close();
  }
  remoteRequestKey_ = key;
  remoteInvitePeerId_ = peerId;
  remotePeerId_ = peerId;
  remotePeerName_ = event.value("peerName").toString();
  if (remotePeerName_.isEmpty())
    remotePeerName_ = peerName(peerId);
  remoteState_ = RemoteState::Incoming;

  QJsonObject requested =
      event.value("requestedPermissions").toObject();
  bool requestedKnown = !requested.isEmpty();
  if (!requestedKnown)
    requested = event.value("permissions").toObject();
  if (event.contains("requestedKnown"))
    requestedKnown = event.value("requestedKnown").toBool();
  const bool reqInput = requestedKnown
                            ? requested.value("input").toBool()
                            : permInput_;
  const bool reqClipboard = requestedKnown
                                ? requested.value("clipboard").toBool()
                                : permClipboard_;
  const bool reqFile =
      requestedKnown ? requested.value("file").toBool() : permFile_;

  auto *dialog = new QDialog(this);
  remoteInviteDialog_ = dialog;
  dialog->setAttribute(Qt::WA_DeleteOnClose);
  dialog->setWindowTitle(QStringLiteral("远程协助邀请"));
  dialog->resize(432, 420);
  auto *lay = new QVBoxLayout(dialog);
  lay->setContentsMargins(26, 24, 26, 22);
  lay->setSpacing(10);
  QString routeText = QStringLiteral("已配对设备");
  for (const auto &d : devices_)
    if (d.deviceId == peerId && !d.routeText().isEmpty())
      routeText = d.routeText();
  auto *title = label(QStringLiteral("共享你的屏幕？"), 20, QFont::DemiBold);
  title->setStyleSheet(QStringLiteral("font-size:20px;font-weight:600;background:transparent;"));
  title->setTextFormat(Qt::PlainText);
  title->setWordWrap(true);
  lay->addWidget(title);
  auto *who = label(QStringLiteral("%1  %2").arg(remotePeerName_.left(64),
        reqInput ? QStringLiteral("申请查看并操作") : QStringLiteral("申请查看")), 15);
  who->setTextFormat(Qt::PlainText);
  who->setWordWrap(true);
  lay->addWidget(who);
  auto *deadline = muted(routeText, 12);
  lay->addWidget(deadline);
  const QString safety = event.value("safetyCode").toString();
  if (!safety.isEmpty()) {
    auto *code = label(QStringLiteral("核对安全码    %1").arg(safety), 16, QFont::DemiBold);
    code->setTextFormat(Qt::PlainText);
    code->setStyleSheet(QStringLiteral("background:rgba(40,147,118,0.10);border-radius:10px;"
                                      "font-weight:600;font-size:16px;padding:12px;"));
    lay->addWidget(code);
  }
  const QString reason = event.value("reason").toString();
  if (!reason.isEmpty() && !reason.startsWith(QStringLiteral("请求控制")) &&
      reason != QStringLiteral("申请共享屏幕") &&
      reason != QStringLiteral("申请操作你的设备") &&
      reason != QStringLiteral("申请仅查看你的屏幕")) {
    auto *why = muted(reason.left(120), 12);
    why->setTextFormat(Qt::PlainText);
    why->setWordWrap(true);
    lay->addWidget(why);
  }
  if (!requestedKnown)
    lay->addWidget(muted(
        QStringLiteral("对方申请权限明细未随邀请到达,以下按本机默认"
                       "预选,请确认后再允许"),
        12));
  auto *permCard = glassCard();
  auto *permLay = vbox(permCard, 16, 6);
  permLay->addWidget(sectionTitle(QStringLiteral("本次允许对方")));
  auto *viewBox = new QCheckBox(QStringLiteral("查看屏幕"));
  viewBox->setChecked(true);
  viewBox->setEnabled(false);
  auto *inputBox = new QCheckBox(QStringLiteral("操作鼠标和键盘"));
  inputBox->setChecked(reqInput && permInput_);
  inputBox->setEnabled(!requestedKnown || reqInput);
  if (requestedKnown && !reqInput)
    inputBox->setText(QStringLiteral("操作(对方未申请)"));
  auto *clipBox = new QCheckBox(QStringLiteral("同步剪贴板"));
  clipBox->setChecked(reqClipboard && permClipboard_);
  clipBox->setEnabled(!requestedKnown || reqClipboard);
  if (requestedKnown && !reqClipboard)
    clipBox->setText(QStringLiteral("同步剪贴板(对方未申请)"));
  auto *fileBox = new QCheckBox(QStringLiteral("传输文件"));
  fileBox->setChecked(reqFile && permFile_);
  fileBox->setEnabled(!requestedKnown || reqFile);
  if (requestedKnown && !reqFile)
    fileBox->setText(QStringLiteral("传输文件(对方未申请)"));
  permLay->addWidget(viewBox);
  permLay->addWidget(inputBox);
  permLay->addWidget(clipBox);
  permLay->addWidget(fileBox);
  auto *asRequested = dlgBtn(QStringLiteral("按申请允许"));
  QStringList requestedNames{QStringLiteral("屏幕")};
  if (reqInput) requestedNames << QStringLiteral("操作");
  if (reqClipboard) requestedNames << QStringLiteral("剪贴板");
  if (reqFile) requestedNames << QStringLiteral("文件");
  asRequested->setText(QStringLiteral("按申请允许 · ") + requestedNames.join(QStringLiteral("、")));
  asRequested->setAutoDefault(false);
  permLay->addWidget(asRequested);
  lay->addWidget(permCard);
  lay->addWidget(muted(QStringLiteral("仅本次生效。共享期间可随时断开。"), 12));
  lay->addStretch();
  auto *ops = new QHBoxLayout;
  ops->setSpacing(12);
  auto *accept = dlgBtn(QStringLiteral("允许"), true);
  auto *reject = dlgBtn(QStringLiteral("拒绝"));
  reject->setMinimumHeight(40);
  accept->setMinimumHeight(40);
  ops->addWidget(reject, 1);
  ops->addWidget(accept, 1);
  lay->addLayout(ops);
  accept->setAutoDefault(false);
  reject->setDefault(true);
  auto *clock = new QTimer(dialog);
  const auto expires = event.value("deadlineMs").toInteger();
  auto tick = [=] {
    const auto left = expires - QDateTime::currentMSecsSinceEpoch();
    if (expires > 0) {
      deadline->setText(routeText + QStringLiteral("   ·   %1 秒后过期").arg(qMax<qint64>(0, (left + 999) / 1000)));
      accept->setEnabled(left > 0);
    }
    asRequested->setVisible(requestedKnown && (reqInput != inputBox->isChecked() ||
        reqClipboard != clipBox->isChecked() || reqFile != fileBox->isChecked()));
    asRequested->setEnabled(accept->isEnabled());
    accept->setText(inputBox->isChecked() ? QStringLiteral("允许操作") : QStringLiteral("共享屏幕"));
  };
  connect(clock, &QTimer::timeout, dialog, tick);
  for (auto *box : {inputBox, clipBox, fileBox})
    connect(box, &QCheckBox::toggled, dialog, tick);
  connect(asRequested, &QPushButton::clicked, dialog, [=] {
    inputBox->setChecked(reqInput);
    clipBox->setChecked(reqClipboard);
    fileBox->setChecked(reqFile);
    accept->click();
  });
  tick();
  clock->start(500);
  auto responded = std::make_shared<bool>(false);
  connect(accept, &QPushButton::clicked, this,
          [this, dialog, inputBox, clipBox, fileBox, responded, key] {
            *responded = true;
            const bool input = inputBox->isChecked();
            const bool clipboard = clipBox->isChecked();
            const bool file = fileBox->isChecked();
            dialog->close();
            remoteRespond(true, key, input, clipboard, file);
          });
  connect(reject, &QPushButton::clicked, dialog, &QDialog::reject);
  connect(dialog, &QDialog::finished, this, [this, dialog, responded, key] {
    if (remoteInviteDialog_ != dialog) return;
    remoteInviteDialog_ = nullptr;
    remoteInvitePeerId_.clear();
    if (!*responded && remoteState_ == RemoteState::Incoming)
      remoteRespond(false, key);
  });
  dialog->setAttribute(Qt::WA_ShowWithoutActivating);
  if (!demoMode_) {
    if (inviteAwaitingPeerId_ == peerId) {
      inviteAwaitingPeerId_.clear();
      inviteAwaitingPeerName_.clear();
    }
    remoteLog(QStringLiteral("收到 %1 的协助申请").arg(remotePeerName_));
    notifyDesktop(QStringLiteral("LittleLaw 协助请求"),
                  QStringLiteral("%1 请求查看你的屏幕").arg(remotePeerName_),
                  QStringLiteral("remote"));
  }
  dialog->show();
  if (!demoMode_) QApplication::alert(dialog);
}

void MainWindow::syncCallRemoteState() {
  if (!realMode())
    return;
  QString err;
  const QJsonObject callOut =
      engine_->call(QStringLiteral("call.state"), {}, &err);
  if (err.isEmpty()) {
    const QJsonObject call = callOut.value("call").toObject();
    const QString state = call.value("state").toString();
    const QString peerId = call.value("peerId").toString();
    // 真实通话媒体随状态启停(采集/播放,见 media.cpp)。
    callMedia_->sync(state, call.value("video").toBool(),
                     call.value("muted").toBool(),
                     call.value("cameraOff").toBool());
    webrtc_->syncCall(state, call.value("cameraOff").toBool());
    if (state == QStringLiteral("idle"))
      remoteVideoFrame_ = QPixmap();
    if (state == QStringLiteral("incoming") && !peerId.isEmpty()) {
      showIncomingCall(peerId, call.value("video").toBool());
    } else if (state == QStringLiteral("outgoing") ||
               state == QStringLiteral("connecting") ||
               state == QStringLiteral("active")) {
      if (!callDialog_ &&
          property("callAutoOpenedFor").toString() != peerId) {
        setProperty("callAutoOpenedFor", peerId);
        showCallDialog(peerId, peerName(peerId));
      }
    } else if (state == QStringLiteral("idle")) {
      setProperty("callAutoOpenedFor", QString());
    }
  }
  err.clear();
  const QJsonObject remoteOut =
      engine_->call(QStringLiteral("remote.state"), {}, &err);
  if (!err.isEmpty()) {
    if (remoteState_ == RemoteState::Idle &&
        screenCapture_->isCapturing())
      screenCapture_->stop();
    return;
  }
  {
    QString pubErr;
    const QJsonObject pub =
        engine_->call(QStringLiteral("remote.publicInfo"), {}, &pubErr);
    if (pubErr.isEmpty())
      publicRemote_ = pub.value(QStringLiteral("public")).toObject();
  }
  const QJsonObject remote = remoteOut.value("remote").toObject();
  const QString state = remote.value("state").toString();
  const QString peerId = remote.value("peerId").toString();
  remoteRole_ = remote.value("role").toString();
  const QJsonObject session =
      remote.contains("hostSession") &&
              !remote.value("hostSession").isNull()
          ? remote.value("hostSession").toObject()
          : remote.value("controllerSession").toObject();
  const QJsonObject perms = session.value("permissions").toObject();
  setProperty("remoteKeyAccess", session.value("unattended").toBool());
  grantedInput_ = perms.value("input").toBool();
  grantedClipboard_ = perms.value("clipboardToHost").toBool();
  grantedFile_ = perms.value("file").toBool();
  if (state != QStringLiteral("incoming") && remoteInviteDialog_) {
    auto *old = remoteInviteDialog_;
    remoteInviteDialog_ = nullptr;
    old->close();
  }
  if (state != QStringLiteral("active")) {
    webrtcRemoteFrame_ = {};
    webrtcRemoteFrameAtMs_ = 0;
  }
  if (state == QStringLiteral("incoming") && !peerId.isEmpty()) {
    remoteState_ = RemoteState::Incoming;
    showRemoteInvite(remote.value("pendingRequest").toObject());
  } else if (state == QStringLiteral("active")) {
    remoteState_ = RemoteState::Active;
    if (!peerId.isEmpty()) {
      if (remotePeerId_ != peerId || remotePeerName_.isEmpty())
        remotePeerName_ = peerName(peerId);
      remotePeerId_ = peerId;
      if (inviteAwaitingPeerId_ == peerId) {
        inviteAwaitingPeerId_.clear();
        inviteAwaitingPeerName_.clear();
      }
    }
    if (property("remoteAutoOpenedFor").toString() != peerId) {
      setProperty("remoteAutoOpenedFor", peerId);
      if (!remoteWindow_) showRemoteWindow();
    }
  } else if (state == QStringLiteral("requesting")) {
    remoteState_ = RemoteState::Requesting;
    if (!peerId.isEmpty())
      remotePeerId_ = peerId;
  } else if (state == QStringLiteral("idle")) {
    remoteState_ = RemoteState::Idle;
    if (remoteWindow_) remoteWindow_->close();
    remotePeerId_.clear();
    remotePeerName_.clear();
    setProperty("remoteAutoOpenedFor", QString());
  }
  webrtc_->syncRemote(
      state, remoteRole_, peerId,
      publicRemote_.value("hostState").toString() ==
          QStringLiteral("active"));
  // Only a paired host has a WebRTC media channel.
  const bool hostActive = state == QStringLiteral("active") &&
                          remoteRole_ == QStringLiteral("host");
  if (hostActive) {
    if (!screenCapture_->isCapturing())
      screenCapture_->start();
  } else if (screenCapture_->isCapturing()) {
    screenCapture_->stop();
  }
}

void MainWindow::showRemoteWindow() {
  if (remoteState_ == RemoteState::Incoming) {
    if (!remoteInviteDialog_) syncCallRemoteState();
    if (remoteInviteDialog_) {
      remoteInviteDialog_->raise();
      remoteInviteDialog_->activateWindow();
    }
    return;
  }
  if (remoteState_ == RemoteState::Idle) return;
  if (remoteWindow_) {
    remoteWindow_->show();
    remoteWindow_->raise();
    remoteWindow_->activateWindow();
    return;
  }
  const bool controller = remoteRole_ == QStringLiteral("controller");
  auto *dialog = new QDialog(controller ? this : nullptr);
  if (!controller) {
    dialog->setWindowFlags(Qt::Tool | Qt::WindowStaysOnTopHint | Qt::FramelessWindowHint);
    dialog->setAttribute(Qt::WA_ShowWithoutActivating);
    dialog->setStyleSheet(styleSheet());
    connect(this, &QObject::destroyed, dialog, &QObject::deleteLater);
  }
  remoteWindow_ = dialog;
  dialog->setAttribute(Qt::WA_DeleteOnClose);
  dialog->setWindowFlag(Qt::WindowMaximizeButtonHint, controller);
  dialog->setWindowTitle(QStringLiteral("远程协助 · %1").arg(remotePeerName_));
  dialog->resize((controller ? QSize(1100, 720) : QSize(460, 310))
                     .boundedTo(dialog->screen()->availableGeometry().size() * .92));
  auto *layout = new QVBoxLayout(dialog);
  layout->setContentsMargins(18, 14, 18, 14);
  layout->setSpacing(12);
  auto *head = new QHBoxLayout;
  auto *name = label(remotePeerName_, 18, QFont::DemiBold);
  name->setTextFormat(Qt::PlainText);
  name->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
  head->addWidget(name, 1);
  auto *mode = label(QString(), 13, QFont::DemiBold, QColor("#14745d"));
  head->addWidget(mode);
  auto *end = dlgBtn(QStringLiteral("断开"));
  end->setStyleSheet(QStringLiteral(
      "QPushButton { color:white;background:#ba3c3c;border:0;border-radius:12px;padding:9px 18px; }"
      "QPushButton:hover { background:#a53131; }"));
  head->addWidget(end);
  layout->addLayout(head);
  connect(end, &QPushButton::clicked, dialog, [this, dialog] {
    remoteEnd();
    dialog->close();
  });

  auto *notice = muted(QString(), 13);
  notice->setObjectName(QStringLiteral("remoteNotice"));
  notice->setTextFormat(Qt::PlainText);
  notice->setWordWrap(true);
  notice->hide();
  layout->addWidget(notice);
  auto *info = muted(QString(), 12);
  info->setTextFormat(Qt::PlainText);
  info->setWordWrap(true);
  auto *timer = new QTimer(dialog);
  if (controller) {
    auto *canvas = new RemoteCanvas(dialog);
    canvas->onInput = [this](const QJsonObject &event) {
      if (grantedInput_ && remoteRole_ == QStringLiteral("controller"))
        remoteSendInput(event);
    };
    layout->addWidget(canvas, 1);
    auto *toolbar = glassCard();
    auto *tools = hbox(toolbar, 10, 8);
    auto *pause = dlgBtn(QStringLiteral("暂停操作"));
    pause->setCheckable(true);
    auto *clip = dlgBtn(QStringLiteral("发送剪贴板"));
    auto *file = dlgBtn(QStringLiteral("发送文件"));
    auto *full = dlgBtn(QStringLiteral("全屏"));
    full->setToolTip(QStringLiteral("切换全屏 (F11)"));
    for (auto *button : {pause, clip, file, full}) {
      button->setAutoDefault(false);
      tools->addWidget(button);
    }
    auto *navigation = new QWidget;
    auto *nav = new QHBoxLayout(navigation);
    nav->setContentsMargins(0, 0, 0, 0);
    for (auto [title, key] : QList<QPair<QString, int>>{
        {QStringLiteral("返回"), Qt::Key_Escape}, {QStringLiteral("主页"), Qt::Key_Home},
        {QStringLiteral("最近任务"), Qt::Key_Tab}}) {
      auto *button = dlgBtn(title);
      nav->addWidget(button);
      connect(button, &QPushButton::clicked, dialog, [this, canvas, key] {
        if (!canvas->inputEnabled || canvas->frameSize().isEmpty()) return;
        for (auto kind : {"keyDown", "keyUp"}) remoteSendInput({{"kind", kind}, {"key", key}});
        canvas->setFocus();
      });
    }
    tools->insertWidget(1, navigation);
    tools->insertStretch(1);
    layout->addWidget(toolbar);
    connect(full, &QPushButton::clicked, dialog, [=] {
      if (dialog->isFullScreen()) dialog->showNormal();
      else dialog->showFullScreen();
      full->setText(dialog->isFullScreen() ? QStringLiteral("退出全屏") : QStringLiteral("全屏"));
      canvas->setFocus();
    });
    auto *shortcut = new QShortcut(QKeySequence(Qt::Key_F11), dialog);
    connect(shortcut, &QShortcut::activated, full, &QPushButton::click);
    connect(pause, &QPushButton::toggled, dialog, [this, canvas, pause](bool paused) {
      canvas->releaseInput();
      canvas->inputEnabled = !paused && grantedInput_;
      pause->setText(paused ? QStringLiteral("恢复操作") : QStringLiteral("暂停操作"));
      canvas->setFocus();
    });
    connect(clip, &QPushButton::clicked, dialog, [this] {
      const auto text = QApplication::clipboard()->text();
      if (!grantedClipboard_ || text.isEmpty()) {
        hint(QStringLiteral("剪贴板没有可发送的文本"));
        return;
      }
      remoteSendInput({{"kind", "clipboard"}, {"text", text},
                       {"dataBase64", QString::fromLatin1(text.toUtf8().toBase64())}});
    });
    connect(file, &QPushButton::clicked, dialog, [this, dialog] {
      const QString target = remotePeerId_;
      const auto paths = QFileDialog::getOpenFileNames(dialog, QStringLiteral("发送文件到对方"));
      if (!grantedFile_ || target != remotePeerId_ || remoteState_ != RemoteState::Active) return;
      for (const auto &path : paths) {
        QString err;
        engine_->call(QStringLiteral("transfer.sendFile"), {{"peerId", target}, {"path", path}}, &err);
        if (!err.isEmpty()) hint(QStringLiteral("发送失败 · %1").arg(err));
      }
      if (!paths.isEmpty()) refreshAll();
    });
    auto update = [=] {
      const bool active = remoteState_ == RemoteState::Active;
      const bool control = active && grantedInput_;
      end->setText(active ? QStringLiteral("断开") : QStringLiteral("取消申请"));
      pause->setVisible(control);
      const auto target = std::find_if(devices_.cbegin(), devices_.cend(), [this](const Device &d) {
        return d.deviceId == remotePeerId_;
      });
      navigation->setVisible(control && target != devices_.cend() &&
          target->platform.compare("android", Qt::CaseInsensitive) == 0);
      navigation->setEnabled(!pause->isChecked() && !webrtcRemoteFrame_.isNull());
      clip->setVisible(active && grantedClipboard_);
      file->setVisible(active && grantedFile_);
      canvas->inputEnabled = control && !pause->isChecked();
      mode->setText(!active ? QStringLiteral("等待授权")
                    : !control ? QStringLiteral("仅查看")
                    : pause->isChecked() ? QStringLiteral("操作已暂停") : QStringLiteral("可操作"));
      if (!active) {
        const bool trusted = property("verifyingAccessKey").toBool();
        canvas->setNote(trusted ? QStringLiteral("正在验证预授权密钥") : QStringLiteral("等待对方确认共享屏幕"));
        info->setText(trusted ? QStringLiteral("仅在对方已为此设备预授权时直接连接")
                              : QStringLiteral("对方确认前无法查看画面或操作设备"));
        return;
      }
      if (!webrtcRemoteFrame_.isNull()) {
        canvas->setFrame(webrtcRemoteFrame_);
        const auto size = canvas->frameSize();
        info->setText(QStringLiteral("%1 × %2    ·    %3").arg(size.width()).arg(size.height())
            .arg(canvas->inputEnabled ? QStringLiteral("单击画面操作，滚轮滚动，F11 全屏")
                                      : QStringLiteral("当前不会发送键盘和鼠标操作")));
      } else {
        canvas->setNote(QStringLiteral("已连接，等待共享画面"));
        info->setText(webrtc_->remoteStatus());
      }
    };
    update();
    connect(timer, &QTimer::timeout, dialog, update);
    timer->start(50);
    canvas->setFocus();
  } else {
    auto *card = glassCard();
    layout->setContentsMargins(12, 8, 12, 8);
    layout->setSpacing(6);
    auto *details = vbox(card, 12, 6);
    auto *permissions = label(QString(), 13);
    permissions->setWordWrap(true);
    details->addWidget(permissions);
    details->addWidget(info);
    layout->addWidget(card);
    auto *toggle = dlgBtn(QStringLiteral("收起"));
    toggle->setCheckable(true);
    head->insertWidget(2, toggle);
    auto anchor = [dialog] {
      const QRect area = dialog->screen()->availableGeometry().adjusted(12, 12, -12, -12);
      dialog->layout()->activate();
      dialog->setFixedSize(qMin(450, area.width()), dialog->sizeHint().height());
      dialog->move(area.right() - dialog->width() + 1, area.bottom() - dialog->height() + 1);
    };
    connect(toggle, &QPushButton::toggled, dialog, [=](bool compact) {
      toggle->setText(compact ? QStringLiteral("详情") : QStringLiteral("收起"));
      card->setVisible(!compact);
      anchor();
    });
    connect(dialog->screen(), &QScreen::availableGeometryChanged, dialog, anchor);
    auto update = [=] {
      const auto prefix = property("remoteKeyAccess").toBool() ? QStringLiteral("密钥 · ") : QString();
      mode->setText(prefix + (grantedInput_ ? QStringLiteral("正在被控") : QStringLiteral("共享中")));
      permissions->setText(QStringList{grantedInput_ ? QStringLiteral("允许键鼠") : QStringLiteral("禁止键鼠"),
                                      grantedClipboard_ ? QStringLiteral("允许剪贴板") : QStringLiteral("禁止剪贴板"),
                                      grantedFile_ ? QStringLiteral("允许文件") : QStringLiteral("禁止文件")}
                                   .join(QStringLiteral("  ·  ")));
      info->setText(demoMode_ ? QStringLiteral("演示 · 未共享实际画面")
                              : screenCapture_->status() + QStringLiteral("  ") + webrtc_->remoteStatus());
      anchor();
    };
    update();
    connect(timer, &QTimer::timeout, dialog, update);
    timer->start(500);
  }
  if (controller) layout->addWidget(info);
  for (auto *button : dialog->findChildren<QPushButton *>()) button->setAutoDefault(false);
  connect(dialog, &QDialog::finished, this, [this, dialog, timer, controller] {
    timer->stop();
    if (remoteWindow_ != dialog) return;
    remoteWindow_ = nullptr;
    if (!controller && remoteState_ == RemoteState::Active) remoteEnd();
  });
  dialog->show();
}

void MainWindow::showMediaPreview(const QVector<MediaItem> &items,
                                  int index) {
  if (items.isEmpty())
    return;
  auto *dialog = new QDialog(this);
  dialog->setAttribute(Qt::WA_DeleteOnClose);
  dialog->setWindowTitle(QStringLiteral("预览"));
  dialog->setStyleSheet(QStringLiteral("background:#000000;color:#ffffff;"));
  auto *lay = new QVBoxLayout(dialog);
  lay->setContentsMargins(0, 0, 0, 0);
  lay->setSpacing(0);

  // 顶栏:左关闭,中计数,右感叹号(点开才显示信息参数)
  auto *top = new QHBoxLayout;
  top->setContentsMargins(10, 8, 10, 8);
  auto *closeBtn = new QPushButton(QStringLiteral("✕"));
  closeBtn->setFixedSize(34, 34);
  closeBtn->setCursor(Qt::PointingHandCursor);
  closeBtn->setStyleSheet(
      QStringLiteral("QPushButton{background:rgba(255,255,255,0.16);"
                     "border:1px solid rgba(255,255,255,0.35);"
                     "border-radius:17px;color:#ffffff;font-size:15px;}"
                     "QPushButton:hover{background:rgba(255,255,255,0.28);}"));
  auto *counter = new QLabel;
  counter->setStyleSheet(QStringLiteral("color:#ffffff;"));
  counter->setAlignment(Qt::AlignCenter);
  auto *infoBtn = new QPushButton(QStringLiteral("!"));
  infoBtn->setToolTip(QStringLiteral("查看信息参数"));
  infoBtn->setFixedSize(34, 34);
  infoBtn->setCursor(Qt::PointingHandCursor);
  infoBtn->setStyleSheet(
      QStringLiteral("QPushButton{background:rgba(255,255,255,0.16);"
                     "border:1px solid rgba(255,255,255,0.35);"
                     "border-radius:17px;color:#ffffff;font-size:16px;"
                     "font-weight:700;}"
                     "QPushButton:hover{background:rgba(255,255,255,0.28);}"));
  top->addWidget(closeBtn);
  top->addWidget(counter, 1);
  top->addWidget(infoBtn);
  lay->addLayout(top);
  connect(closeBtn, &QPushButton::clicked, dialog, &QDialog::close);

  auto *stackHost = new QWidget;
  auto *stackLay = new QVBoxLayout(stackHost);
  stackLay->setContentsMargins(0, 0, 0, 0);
  lay->addWidget(stackHost, 1);

  auto *nav = new QHBoxLayout;
  nav->setContentsMargins(12, 8, 12, 12);
  auto *prevBtn = dlgBtn(QStringLiteral("‹ 上一张"));
  auto *nextBtn = dlgBtn(QStringLiteral("下一张 ›"));
  nav->addWidget(prevBtn);
  nav->addStretch();
  nav->addWidget(nextBtn);
  if (items.size() > 1)
    lay->addLayout(nav);

  // 信息参数面板(默认隐藏,感叹号点开才显示)
  auto *infoPanel = new QWidget;
  infoPanel->setStyleSheet(
      QStringLiteral("background:rgba(20,20,20,0.92);color:#ffffff;"));
  auto *infoLay = new QVBoxLayout(infoPanel);
  auto *infoText = new QLabel;
  infoText->setStyleSheet(QStringLiteral("color:#ffffff;"));
  infoText->setWordWrap(true);
  infoText->setTextInteractionFlags(Qt::TextSelectableByMouse);
  infoLay->addWidget(infoText);
  auto *infoOps = new QHBoxLayout;
  auto *forwardBtn = dlgBtn(QStringLiteral("转发"), true);
  auto *decryptBtn = dlgBtn(QStringLiteral("解密导出"));
  infoOps->addWidget(forwardBtn);
  infoOps->addWidget(decryptBtn);
  infoOps->addStretch();
  infoLay->addLayout(infoOps);
  infoPanel->hide();
  lay->addWidget(infoPanel);
  connect(infoBtn, &QPushButton::clicked, dialog,
          [infoPanel] { infoPanel->setVisible(!infoPanel->isVisible()); });

  auto current = std::make_shared<int>(
      qBound(0, index, int(items.size()) - 1));
  auto generation = std::make_shared<int>(0);
  auto showItem = std::make_shared<std::function<void(int)>>();
  *showItem = [this, dialog, stackLay, counter, infoText, items, current,
               showItem, prevBtn, nextBtn, generation](int idx) {
    *current = qBound(0, idx, int(items.size()) - 1);
    const int gen = ++(*generation);
    prevBtn->setEnabled(*current > 0);
    nextBtn->setEnabled(*current + 1 < items.size());
    const MediaItem &item = items[*current];
    counter->setText(items.size() > 1
                         ? QStringLiteral("%1 / %2")
                               .arg(*current + 1)
                               .arg(items.size())
                         : QString());
    while (QLayoutItem *child = stackLay->takeAt(0)) {
      if (QWidget *w = child->widget())
        w->deleteLater();
      delete child;
    }
    const bool exists =
        !item.path.isEmpty() && QFileInfo::exists(item.path) &&
        !item.path.endsWith(QStringLiteral(".llenc"));
    QString dims;
    if (!exists) {
      auto *box = new QWidget;
      auto *bl = new QVBoxLayout(box);
      bl->setAlignment(Qt::AlignCenter);
      auto *msg = new QLabel(
          item.path.endsWith(QStringLiteral(".llenc"))
              ? QStringLiteral("该文件为旧保险库加密文件,点右上角 ! "
                               "解密导出后查看")
              : item.isVideo()
                    ? QStringLiteral("视频尚未下载到本机")
                    : QStringLiteral("图片尚未下载到本机"));
      msg->setStyleSheet(QStringLiteral("color:#ffffff;font-size:16px;"));
      msg->setAlignment(Qt::AlignCenter);
      bl->addWidget(msg);
      auto *sub = new QLabel(
          QStringLiteral("%1 · %2").arg(item.name, item.state));
      sub->setStyleSheet(QStringLiteral("color:#bbbbbb;"));
      sub->setAlignment(Qt::AlignCenter);
      bl->addWidget(sub);
      if (item.received && !item.done && !item.msgId.isEmpty()) {
        auto *receive = dlgBtn(QStringLiteral("接收文件"), true);
        connect(receive, &QPushButton::clicked, this,
                [this, item] {
                  QString err;
                  engine_->call(
                      QStringLiteral("transfer.receiveFile"),
                      QJsonObject{{"peerId", item.peerId},
                                  {"msgId", item.msgId}},
                      &err);
                  hint(err.isEmpty()
                           ? QStringLiteral("已开始接收,收完后重新打开预览")
                           : QStringLiteral("接收失败:%1").arg(err));
                  refreshAll();
                });
        bl->addWidget(receive, 0, Qt::AlignCenter);
      }
      stackLay->addWidget(box);
    } else if (item.isVideo()) {
#ifdef LL_HAVE_QT_MULTIMEDIA
      auto *box = new QWidget;
      auto *bl = new QVBoxLayout(box);
      auto *videoWidget = new QVideoWidget(box);
      auto *player = new QMediaPlayer(box);
      player->setVideoOutput(videoWidget);
      player->setAudioOutput(new QAudioOutput(player));
      player->setSource(QUrl::fromLocalFile(item.path));
      bl->addWidget(videoWidget, 1);
      auto *controls = new QHBoxLayout;
      auto *playBtn = dlgBtn(QStringLiteral("暂停"));
      auto *slider = new QSlider(Qt::Horizontal);
      slider->setRange(0, 0);
      connect(playBtn, &QPushButton::clicked, player,
              [player, playBtn] {
                if (player->playbackState() ==
                    QMediaPlayer::PlayingState) {
                  player->pause();
                  playBtn->setText(QStringLiteral("播放"));
                } else {
                  player->play();
                  playBtn->setText(QStringLiteral("暂停"));
                }
              });
      connect(player, &QMediaPlayer::durationChanged, slider,
              [slider](qint64 dur) { slider->setRange(0, int(dur)); });
      connect(player, &QMediaPlayer::positionChanged, slider,
              [slider](qint64 pos) {
                if (!slider->isSliderDown())
                  slider->setValue(int(pos));
              });
      connect(slider, &QSlider::sliderMoved, player,
              [player](int pos) { player->setPosition(pos); });
      controls->addWidget(playBtn);
      controls->addWidget(slider, 1);
      bl->addLayout(controls);
      stackLay->addWidget(box);
      player->play();
      dims = QStringLiteral("%1×%2")
                 .arg(videoWidget->width())
                 .arg(videoWidget->height());
#else
      auto *box = new QWidget;
      auto *bl = new QVBoxLayout(box);
      bl->setAlignment(Qt::AlignCenter);
      auto *msg = new QLabel(QStringLiteral(
          "当前构建未带 Qt Multimedia,无法内嵌播放视频"));
      msg->setStyleSheet(QStringLiteral("color:#ffffff;font-size:15px;"));
      msg->setAlignment(Qt::AlignCenter);
      bl->addWidget(msg);
      auto *open = dlgBtn(QStringLiteral("用系统播放器打开"), true);
      connect(open, &QPushButton::clicked, this, [item] {
        QDesktopServices::openUrl(QUrl::fromLocalFile(item.path));
      });
      bl->addWidget(open, 0, Qt::AlignCenter);
      stackLay->addWidget(box);
#endif
    } else {
      auto *canvas = new MediaCanvas;
      canvas->setLoading();
      // 原图尺寸只读文件头;解码降采样到全屏显示尺寸,
      // 后台线程 + 缓存,滑动切换不卡 UI。邻图预载。
      QImageReader header(item.path);
      const QSize orig = header.size();
      if (orig.isValid())
        dims = QStringLiteral("%1×%2").arg(orig.width()).arg(orig.height());
      const QSize maxSize(1920, 1080);
      const QString path = item.path;
      QPointer<MediaCanvas> guard(canvas);
      QThreadPool::globalInstance()->start(
          [path, maxSize, guard, dialog, generation, gen] {
            const QImage image = loadScaledImage(path, maxSize);
            QMetaObject::invokeMethod(
                dialog,
                [guard, image, generation, gen] {
                  if (guard && *generation == gen)
                    guard->setPixmap(QPixmap::fromImage(image));
                },
                Qt::QueuedConnection);
          });
      for (int dir : {-1, 1}) {
        const int neighbor = *current + dir;
        if (neighbor >= 0 && neighbor < items.size() &&
            !items[neighbor].isVideo())
          preloadImage(items[neighbor].path, maxSize);
      }
      canvas->onSwipe = [showItem, current](int dir) {
        (*showItem)(*current + dir);
      };
      stackLay->addWidget(canvas);
      canvas->setFocus();
    }
    const qint64 size = item.size >= 0
                            ? item.size
                            : (exists ? QFileInfo(item.path).size() : -1);
    infoText->setText(
        QStringLiteral("%1\n类型:%2\n大小:%3\n尺寸:%4\n状态:%5\n"
                       "对方:%6\n时间:%7\n本机路径:%8")
            .arg(item.name,
                 item.isVideo() ? QStringLiteral("视频")
                                : QStringLiteral("图片"),
                 formatBytesQt(size),
                 dims.isEmpty() ? QStringLiteral("—") : dims, item.state,
                 item.peer, item.time,
                 exists ? item.path : QStringLiteral("未下载到本机")));
  };
  connect(forwardBtn, &QPushButton::clicked, this,
          [this, items, current] {
            forwardFile(items[*current].path, QString());
          });
  connect(decryptBtn, &QPushButton::clicked, this,
          [this, items, current] {
            const MediaItem &item = items[*current];
            if (item.path.endsWith(QStringLiteral(".llenc")))
              decryptExportFile(item.path, item.name);
            else
              hint(QStringLiteral("该文件为明文原名,可直接打开"));
          });
  connect(prevBtn, &QPushButton::clicked, dialog,
          [showItem, current] { (*showItem)(*current - 1); });
  connect(nextBtn, &QPushButton::clicked, dialog,
          [showItem, current] { (*showItem)(*current + 1); });
  auto *leftKey = new QShortcut(QKeySequence(Qt::Key_Left), dialog);
  connect(leftKey, &QShortcut::activated, dialog,
          [showItem, current] { (*showItem)(*current - 1); });
  auto *rightKey = new QShortcut(QKeySequence(Qt::Key_Right), dialog);
  connect(rightKey, &QShortcut::activated, dialog,
          [showItem, current] { (*showItem)(*current + 1); });
  (*showItem)(*current);
  dialog->showFullScreen();
}

void MainWindow::showCallDialog(const QString &peerId,
                                const QString &peerName) {
  if (callDialog_) {
    callDialog_->raise();
    callDialog_->activateWindow();
    return;
  }
  auto *dialog = new QDialog(this);
  callDialog_ = dialog;
  dialog->setAttribute(Qt::WA_DeleteOnClose);
  dialog->setWindowTitle(QStringLiteral("通话 · %1").arg(peerName));
  dialog->resize(440, 520);
  auto *lay = new QVBoxLayout(dialog);
  lay->setContentsMargins(28, 26, 28, 24);
  lay->setSpacing(10);
  lay->addWidget(new Avatar(peerName, 72), 0, Qt::AlignHCenter);
  auto *nameLabel = label(peerName, 22, QFont::DemiBold);
  nameLabel->setAlignment(Qt::AlignCenter);
  lay->addWidget(nameLabel);
  QString routeText;
  for (const auto &d : devices_)
    if (d.deviceId == peerId)
      routeText = d.routeText();
  if (!routeText.isEmpty()) {
    auto *route = muted(QStringLiteral("连接模式:%1").arg(routeText), 12);
    route->setAlignment(Qt::AlignCenter);
    lay->addWidget(route);
  }
  auto *stateLabel = muted(QStringLiteral("未通话"), 13);
  stateLabel->setAlignment(Qt::AlignCenter);
  stateLabel->setWordWrap(true);
  lay->addWidget(stateLabel);
  // 对方视频帧(真媒体:callMediaFrame jpeg 解码)与媒体状态。
  auto *videoLabel = new QLabel;
  videoLabel->setAlignment(Qt::AlignCenter);
  videoLabel->setMinimumHeight(200);
  videoLabel->setStyleSheet(
      QStringLiteral("background:#101613;color:#ffffff;border-radius:16px;"));
  videoLabel->hide();
  lay->addWidget(videoLabel, 1);
  auto *mediaLabel = muted(QString(), 11);
  mediaLabel->setAlignment(Qt::AlignCenter);
  mediaLabel->setWordWrap(true);
  lay->addWidget(mediaLabel);

  // iOS 通话式圆形操作区:图标 + 小字,状态切换显隐整组。
  auto *ops = new QHBoxLayout;
  ops->setSpacing(28);
  auto *voice = callBtn(Icon::Phone, QStringLiteral("callGo"),
                        QStringLiteral("语音通话"), true);
  auto *video = callBtn(Icon::Video, QStringLiteral("callNeutral"),
                        QStringLiteral("视频通话"), false);
  auto *accept = callBtn(Icon::Phone, QStringLiteral("callGo"),
                         QStringLiteral("接听"), true);
  auto *reject = callBtn(Icon::Hangup, QStringLiteral("callStop"),
                         QStringLiteral("拒绝"), true);
  auto *mute = callBtn(Icon::Mic, QStringLiteral("callNeutral"),
                       QStringLiteral("静音"), false);
  auto *camera = callBtn(Icon::Video, QStringLiteral("callNeutral"),
                         QStringLiteral("关闭摄像头"), false);
  auto *hangup = callBtn(Icon::Hangup, QStringLiteral("callStop"),
                         QStringLiteral("挂断"), true);
  QLabel *muteCap = nullptr;
  QLabel *cameraCap = nullptr;
  auto *voiceOp = callOp(voice, QStringLiteral("语音通话"));
  auto *videoOp = callOp(video, QStringLiteral("视频通话"));
  auto *acceptOp = callOp(accept, QStringLiteral("接听"));
  auto *rejectOp = callOp(reject, QStringLiteral("拒绝"));
  auto *muteOp = callOp(mute, QStringLiteral("静音"), &muteCap);
  auto *cameraOp =
      callOp(camera, QStringLiteral("关闭摄像头"), &cameraCap);
  auto *hangupOp = callOp(hangup, QStringLiteral("挂断"));
  ops->addStretch();
  for (QWidget *op : {voiceOp, videoOp, rejectOp, acceptOp, muteOp,
                      cameraOp, hangupOp})
    ops->addWidget(op);
  ops->addStretch();
  lay->addLayout(ops);

  auto refreshState = [this, stateLabel, videoLabel, mediaLabel, voice,
                       video, voiceOp, videoOp, acceptOp, rejectOp, muteOp,
                       cameraOp, hangupOp, muteCap, cameraCap, peerId] {
    if (!realMode()) {
      stateLabel->setText(QStringLiteral("内核未连接,无法通话"));
      voice->setEnabled(false);
      video->setEnabled(false);
      acceptOp->hide();
      rejectOp->hide();
      muteOp->hide();
      cameraOp->hide();
      hangupOp->hide();
      return;
    }
    QString err;
    const QJsonObject out =
        engine_->call(QStringLiteral("call.state"), {}, &err);
    if (!err.isEmpty()) {
      stateLabel->setText(QStringLiteral("通话暂不可用:%1").arg(err));
      return;
    }
    const QJsonObject call = out.value(QStringLiteral("call")).toObject();
    const QString state =
        call.value("state").toString(QStringLiteral("idle"));
    const bool isVideo = call.value("video").toBool();
    const bool muted = call.value("muted").toBool();
    const bool cameraOff = call.value("cameraOff").toBool();
    const QString reason = call.value("lastReason").toString();
    QString text;
    if (state == QStringLiteral("idle"))
      text = reason.isEmpty()
                 ? QStringLiteral("选择语音或视频通话")
                 : callReasonText(reason);
    else if (state == QStringLiteral("outgoing"))
      text = QStringLiteral("正在呼叫,等待对方接听…");
    else if (state == QStringLiteral("incoming"))
      text = isVideo ? QStringLiteral("对方请求视频通话")
                     : QStringLiteral("对方请求语音通话");
    else if (state == QStringLiteral("connecting"))
      text = QStringLiteral("对方已接听,正在建立连接…");
    else if (state == QStringLiteral("active")) {
      const qint64 since =
          call.value("startedAtMs").toVariant().toLongLong();
      if (since > 0) {
        const qint64 sec =
            qMax<qint64>(0, (QDateTime::currentMSecsSinceEpoch() - since) /
                                1000);
        text = QStringLiteral("通话中 %1:%2")
                   .arg(sec / 60, 2, 10, QLatin1Char('0'))
                   .arg(sec % 60, 2, 10, QLatin1Char('0'));
      } else {
        text = QStringLiteral("通话中");
      }
      if (muted)
        text += QStringLiteral(" · 已静音");
      if (isVideo && cameraOff)
        text += QStringLiteral(" · 摄像头已关");
    } else {
      text = QStringLiteral("状态:%1").arg(state);
    }
    stateLabel->setText(text);
    // 真实媒体阶段:采集/播放状态 + 对方视频帧如实显示。
    const bool mediaPhase = state == QStringLiteral("connecting") ||
                            state == QStringLiteral("active");
    mediaLabel->setText(mediaPhase ? callMedia_->status() : QString());
    videoLabel->setVisible(isVideo && state != QStringLiteral("idle"));
    if (isVideo && mediaPhase) {
      if (!remoteVideoFrame_.isNull()) {
        videoLabel->setPixmap(remoteVideoFrame_.scaled(
            videoLabel->size().expandedTo(QSize(320, 200)),
            Qt::KeepAspectRatio, Qt::SmoothTransformation));
      } else {
        videoLabel->setText(
            state == QStringLiteral("connecting")
                ? QStringLiteral("已接听,等待对方第一帧视频…")
                : QStringLiteral("等待对方视频帧…(对方摄像头可能已关闭)"));
      }
    } else if (isVideo) {
      videoLabel->setText(QStringLiteral("等待对方接听…"));
    }
    const bool idle = state == QStringLiteral("idle");
    const bool incoming = state == QStringLiteral("incoming");
    voiceOp->setVisible(idle);
    videoOp->setVisible(idle);
    acceptOp->setVisible(incoming);
    rejectOp->setVisible(incoming);
    muteOp->setVisible(!idle && !incoming);
    cameraOp->setVisible(!idle && !incoming);
    hangupOp->setVisible(!idle && !incoming);
    muteCap->setText(muted ? QStringLiteral("取消静音")
                           : QStringLiteral("静音"));
    cameraCap->setText(cameraOff ? QStringLiteral("打开摄像头")
                                 : QStringLiteral("关闭摄像头"));
    Q_UNUSED(peerId);
  };
  refreshState();
  auto *timer = new QTimer(dialog);
  connect(timer, &QTimer::timeout, dialog, refreshState);
  timer->start(250);

  auto dial = [this, peerId, stateLabel, refreshState](bool withVideo) {
    if (!realMode()) {
      stateLabel->setText(QStringLiteral("内核未连接,无法通话"));
      return;
    }
    QString err;
    const QJsonObject out = engine_->call(
        QStringLiteral("call.request"),
        QJsonObject{{"peerId", peerId}, {"video", withVideo}}, &err);
    if (err.isEmpty())
      webrtc_->handleCallOutcome(out);
    if (!err.isEmpty()) {
      stateLabel->setText(QStringLiteral("拨打失败:%1").arg(err));
      return;
    }
    if (!out.value("transportRouted").toBool(true))
      stateLabel->setText(
          QStringLiteral("呼叫信令已排队:中转未连接,对方可能收不到"));
    refreshState();
  };
  connect(voice, &QPushButton::clicked, dialog,
          [dial] { dial(false); });
  connect(video, &QPushButton::clicked, dialog,
          [dial] { dial(true); });
  connect(accept, &QPushButton::clicked, this,
          [this, peerId, stateLabel, refreshState] {
            QString err;
            const QJsonObject respondOut = engine_->call(
                QStringLiteral("call.respond"),
                QJsonObject{{"peerId", peerId}, {"accept", true}}, &err);
            if (err.isEmpty())
              webrtc_->handleCallOutcome(respondOut);
            if (!err.isEmpty())
              stateLabel->setText(
                  QStringLiteral("接听未发出:%1").arg(err));
            refreshState();
          });
  connect(reject, &QPushButton::clicked, this,
          [this, peerId, stateLabel, refreshState] {
            QString err;
            engine_->call(QStringLiteral("call.respond"),
                          QJsonObject{{"peerId", peerId},
                                      {"accept", false}},
                          &err);
            if (!err.isEmpty())
              stateLabel->setText(
                  QStringLiteral("拒绝未发出:%1").arg(err));
            refreshState();
          });
  connect(mute, &QPushButton::clicked, this,
          [this, stateLabel, refreshState] {
            QString err;
            const QJsonObject out =
                engine_->call(QStringLiteral("call.state"), {}, &err);
            const bool muted = out.value("call")
                                   .toObject()
                                   .value("muted")
                                   .toBool();
            engine_->call(QStringLiteral("call.setMuted"),
                          QJsonObject{{"muted", !muted}}, &err);
            if (!err.isEmpty())
              stateLabel->setText(
                  QStringLiteral("静音切换未生效:%1").arg(err));
            refreshState();
          });
  connect(camera, &QPushButton::clicked, this,
          [this, stateLabel, refreshState] {
            QString err;
            const QJsonObject out =
                engine_->call(QStringLiteral("call.state"), {}, &err);
            const bool off = out.value("call")
                                 .toObject()
                                 .value("cameraOff")
                                 .toBool();
            engine_->call(QStringLiteral("call.setCameraOff"),
                          QJsonObject{{"cameraOff", !off}}, &err);
            if (!err.isEmpty())
              stateLabel->setText(
                  QStringLiteral("摄像头切换未生效:%1").arg(err));
            refreshState();
          });
  connect(hangup, &QPushButton::clicked, this,
          [this, peerId, stateLabel, refreshState] {
            webrtc_->stopCall(QStringLiteral("本机挂断"));
            QString err;
            engine_->call(QStringLiteral("call.end"),
                          QJsonObject{{"peerId", peerId}}, &err);
            if (!err.isEmpty())
              stateLabel->setText(
                  QStringLiteral("挂断信令未发出:%1(本地状态以内核为准)")
                      .arg(err));
            refreshState();
          });
  connect(dialog, &QDialog::finished, this, [this, dialog] {
    if (callDialog_ == dialog)
      callDialog_ = nullptr;
  });
  dialog->show();
  dialog->raise();
  dialog->activateWindow();
}

void MainWindow::showForwardPicker(
    const QString &title,
    const std::function<void(const Conversation &)> &onPick) {
  if (!realMode()) {
    hint(QStringLiteral("内核未连接,无法转发"));
    return;
  }
  if (conversations_.isEmpty()) {
    hint(QStringLiteral("暂无其他会话,先配对设备或建群"));
    return;
  }
  auto *dialog = new QDialog(this);
  dialog->setAttribute(Qt::WA_DeleteOnClose);
  dialog->setWindowTitle(title);
  dialog->resize(400, 440);
  auto *lay = new QVBoxLayout(dialog);
  lay->setContentsMargins(22, 20, 22, 18);
  lay->setSpacing(12);
  lay->addWidget(label(QStringLiteral("转发到其他会话/设备:"), 14,
                       QFont::DemiBold));
  auto *scroll = new QScrollArea;
  scroll->setWidgetResizable(true);
  auto *host = new QWidget;
  auto *hl = new QVBoxLayout(host);
  for (const Conversation &conv : conversations_) {
    auto *row = new ClickableFrame;
    row->setObjectName(QStringLiteral("row"));
    auto *rl = hbox(row, 0, 10);
    rl->setContentsMargins(10, 9, 10, 9);
    rl->addWidget(new Avatar(conv.name, 36));
    auto *texts = new QVBoxLayout;
    texts->setSpacing(1);
    texts->addWidget(label(conv.name, 13, QFont::DemiBold));
    QString sub = conv.group ? QStringLiteral("群聊") : QString();
    if (!conv.group) {
      for (const auto &d : devices_)
        if (d.deviceId == conv.peerId)
          sub = d.routeText();
    }
    texts->addWidget(muted(sub, 11));
    rl->addLayout(texts, 1);
    hl->addWidget(row);
    const Conversation target = conv;
    connect(row, &ClickableFrame::clicked, this,
            [this, dialog, target, onPick] {
              dialog->close();
              onPick(target);
            });
  }
  hl->addStretch();
  scroll->setWidget(host);
  lay->addWidget(scroll, 1);
  auto *cancel = dlgBtn(QStringLiteral("取消"));
  connect(cancel, &QPushButton::clicked, dialog, &QDialog::close);
  lay->addWidget(cancel, 0, Qt::AlignRight);
  dialog->show();
}

void MainWindow::forwardText(const QString &text) {
  if (text.isEmpty()) {
    hint(QStringLiteral("空消息无法转发"));
    return;
  }
  showForwardPicker(QStringLiteral("转发消息"),
                    [this, text](const Conversation &target) {
                      QString err;
                      if (target.group) {
                        engine_->call(
                            QStringLiteral("sync.sendGroupText"),
                            QJsonObject{{"groupId", target.groupId},
                                        {"text", text}},
                            &err);
                      } else {
                        engine_->call(
                            QStringLiteral("sync.sendText"),
                            QJsonObject{{"peerId", target.peerId},
                                        {"text", text}},
                            &err);
                      }
                      hint(err.isEmpty()
                               ? QStringLiteral("已转发到「%1」")
                                     .arg(target.name)
                               : QStringLiteral("转发失败:%1").arg(err));
                      refreshAll();
                    });
}

void MainWindow::forwardFile(const QString &path, const QString &caption) {
  if (path.isEmpty() || !QFileInfo::exists(path)) {
    hint(QStringLiteral("文件尚未下载到本机,先接收完成再转发"));
    return;
  }
  showForwardPicker(
      QStringLiteral("转发文件"),
      [this, path, caption](const Conversation &target) {
        QJsonObject fields{{"path", path}};
        if (target.group)
          fields.insert(QStringLiteral("groupId"), target.groupId);
        else
          fields.insert(QStringLiteral("peerId"), target.peerId);
        if (!caption.isEmpty())
          fields.insert(QStringLiteral("caption"), caption);
        QString err;
        engine_->call(QStringLiteral("transfer.sendFile"), fields, &err);
        hint(err.isEmpty()
                 ? QStringLiteral("已转发到「%1」").arg(target.name)
                 : QStringLiteral("转发失败:%1").arg(err));
        refreshAll();
      });
}

void MainWindow::decryptExportFile(const QString &encPath,
                                   const QString &originalName) {
  if (!engine_->isOpen()) {
    hint(QStringLiteral("内核未连接,无法解密导出"));
    return;
  }
  QString name = originalName;
  if (name.isEmpty())
    name = QFileInfo(encPath).fileName();
  if (name.endsWith(QStringLiteral(".llenc")))
    name.chop(6);
  const QString path = QFileDialog::getSaveFileName(
      this, QStringLiteral("解密导出为明文原名"),
      QDir(QStandardPaths::writableLocation(
               QStandardPaths::DocumentsLocation))
          .filePath(name));
  if (path.isEmpty())
    return;
  QString err;
  if (!engine_->vaultDecryptFile(encPath, path, &err)) {
    QMessageBox::warning(this, QStringLiteral("解密导出"), err);
    return;
  }
  hint(QStringLiteral("已解密导出:%1").arg(path));
  QDesktopServices::openUrl(QUrl::fromLocalFile(path));
}
