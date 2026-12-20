// 扫码配对与通话对话框(与 Android/Apple 壳同流程同约定)。
// 扫码:摄像头(Qt Multimedia 可选,构建时有才启用)+ 图片导入 +
// 粘贴配对码三路,LLQ3 分片收集重组,局域网码(LLT1.)/远程码
// (LLB.)自动识别;我的二维码:局域网/远程可切换(局域网同网
// 直连不走中转、2 分钟一次性;远程经中转、10 分钟分片轮播)。
// 通话:约定 call.* facade,内核未提供时如实报错。
#include "mainwindow.h"

#include <QApplication>
#include <QClipboard>
#include <QDateTime>
#include <QDialog>
#include <QFileDialog>
#include <QHBoxLayout>
#include <QImage>
#include <QJsonArray>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QNetworkInterface>
#include <QPlainTextEdit>
#include <QPushButton>
#include <QTabWidget>
#include <QTimer>
#include <QVBoxLayout>

#include "qrcode.h"

#ifdef LL_HAVE_QT_MULTIMEDIA
#include <QCamera>
#include <QMediaCaptureSession>
#include <QMediaDevices>
#include <QVideoFrame>
#include <QVideoSink>
#endif

namespace {

QStringList localIPv4Addresses() {
  QStringList out;
  for (const QHostAddress &addr : QNetworkInterface::allAddresses()) {
    if (addr.protocol() == QAbstractSocket::IPv4Protocol &&
        !addr.isLoopback() && !addr.isLinkLocal())
      out.push_back(addr.toString());
  }
  return out;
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
      QStringLiteral("background:rgba(0,0,0,0.06);border-radius:12px;"));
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

void MainWindow::showCallDialog(const QString &peerId,
                                const QString &peerName) {
  auto *dialog = new QDialog(this);
  dialog->setAttribute(Qt::WA_DeleteOnClose);
  dialog->setWindowTitle(QStringLiteral("通话 · %1").arg(peerName));
  dialog->resize(380, 300);
  auto *lay = new QVBoxLayout(dialog);
  auto *stateLabel = new QLabel(QStringLiteral("未通话"));
  stateLabel->setAlignment(Qt::AlignCenter);
  stateLabel->setWordWrap(true);
  lay->addWidget(stateLabel, 1);
  auto refreshState = [this, stateLabel, peerId] {
    if (!realMode()) {
      stateLabel->setText(QStringLiteral("内核未连接,无法通话"));
      return;
    }
    QString err;
    const QJsonObject out =
        engine_->call(QStringLiteral("call.state"), {}, &err);
    if (!err.isEmpty()) {
      stateLabel->setText(
          QStringLiteral("通话暂不可用:%1\n"
                         "(约定 call.* facade,内核接入后自动可用)")
              .arg(err));
      return;
    }
    const QJsonObject call = out.value(QStringLiteral("call")).toObject();
    const QString state =
        call.value("state").toString(QStringLiteral("idle"));
    stateLabel->setText(
        state == QStringLiteral("idle")      ? QStringLiteral("未通话")
        : state == QStringLiteral("calling") ? QStringLiteral("呼叫中…")
        : state == QStringLiteral("ringing") ? QStringLiteral("对方来电…")
        : state == QStringLiteral("active")  ? QStringLiteral("通话中")
                                             : QStringLiteral("状态:%1")
                                                   .arg(state));
  };
  refreshState();
  auto *timer = new QTimer(dialog);
  connect(timer, &QTimer::timeout, dialog, refreshState);
  timer->start(1000);
  auto *ops = new QHBoxLayout;
  auto *voice = new QPushButton(QStringLiteral("语音通话"));
  auto *video = new QPushButton(QStringLiteral("视频通话"));
  auto *hangup = new QPushButton(QStringLiteral("挂断"));
  auto dial = [this, peerId, stateLabel, refreshState](bool withVideo) {
    if (!realMode()) {
      stateLabel->setText(QStringLiteral("内核未连接,无法通话"));
      return;
    }
    QString err;
    engine_->call(QStringLiteral("call.request"),
                  QJsonObject{{"peerId", peerId}, {"video", withVideo}},
                  &err);
    if (!err.isEmpty())
      stateLabel->setText(QStringLiteral("拨打失败:%1").arg(err));
    refreshState();
  };
  connect(voice, &QPushButton::clicked, dialog,
          [dial] { dial(false); });
  connect(video, &QPushButton::clicked, dialog,
          [dial] { dial(true); });
  connect(hangup, &QPushButton::clicked, dialog,
          [this, peerId, stateLabel, refreshState] {
            QString err;
            engine_->call(QStringLiteral("call.end"),
                          QJsonObject{{"peerId", peerId}}, &err);
            if (!err.isEmpty())
              stateLabel->setText(QStringLiteral("挂断失败:%1").arg(err));
            refreshState();
          });
  ops->addWidget(voice);
  ops->addWidget(video);
  ops->addWidget(hangup);
  lay->addLayout(ops);
  dialog->show();
}
