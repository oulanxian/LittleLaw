#include <QApplication>
#include <QCommandLineParser>
#include <QDir>
#include <QFont>
#include <QIcon>
#include <QPalette>
#include <QStyleFactory>
#include <QSettings>
#include <QStandardPaths>
#include <QSysInfo>
#include <QTimer>
#include <cstdio>
#ifndef _WIN32
#include <csignal>
#endif

#include "engine.h"
#include "mainwindow.h"

int main(int argc, char *argv[]) {
#ifndef _WIN32
  // 内核中转/会话线程向已断开的 socket 写会触发 SIGPIPE,
  // 默认动作杀进程(实测连 wss 中转 exit=141);忽略后 write
  // 返回 EPIPE,由内核自己的重连逻辑处理。
  std::signal(SIGPIPE, SIG_IGN);
#endif
  QApplication app(argc, argv);
  QApplication::setOrganizationName(QStringLiteral("LittleLaw"));
  QApplication::setApplicationName(QStringLiteral("LittleLaw"));
#ifdef LL_APP_VERSION
  QApplication::setApplicationVersion(QStringLiteral(LL_APP_VERSION));
#endif
  // 窗口/任务栏图标:现版二次元图标,经 resources.qrc 内嵌
  // (PNG 由 decode_icons.sh 从 base64 源解码生成)。
  QApplication::setWindowIcon(QIcon(QStringLiteral(":/icon.png")));

  // Fusion + 全量 QSS:Windows 原生样式与自绘主题混排会露出
  // 系统灰边/方角控件,Fusion 让胶囊/玻璃/勾选框跨平台一致
  // (文件选择等静态对话框仍走系统原生)。
  if (QStyle *fusion = QStyleFactory::create(QStringLiteral("Fusion")))
    QApplication::setStyle(fusion);
  // 浅色调色板:Windows 深色模式下未被 QSS 覆盖的角落也不变黑。
  QPalette palette;
  palette.setColor(QPalette::Window, QColor("#f4f9f6"));
  palette.setColor(QPalette::WindowText, QColor("#1d2b27"));
  palette.setColor(QPalette::Base, Qt::white);
  palette.setColor(QPalette::Text, QColor("#1d2b27"));
  palette.setColor(QPalette::Button, QColor("#ffffff"));
  palette.setColor(QPalette::ButtonText, QColor("#2c3f39"));
  palette.setColor(QPalette::Highlight, QColor("#d8f0e4"));
  palette.setColor(QPalette::HighlightedText, QColor("#1d2b27"));
  palette.setColor(QPalette::PlaceholderText, QColor("#9db0a9"));
  QApplication::setPalette(palette);
  // 字体栈:Windows 微软雅黑 UI 为主,Linux/macOS 各走系统中文。
  QFont font;
  font.setFamilies({QStringLiteral("Microsoft YaHei UI"),
                    QStringLiteral("Segoe UI"),
                    QStringLiteral("PingFang SC"),
                    QStringLiteral("Noto Sans CJK SC"),
                    QStringLiteral("sans-serif")});
  font.setPixelSize(13);
  QApplication::setFont(font);

  QCommandLineParser parser;
  parser.setApplicationDescription(
      QStringLiteral("LittleLaw 桌面壳(Qt6 Widgets + llcore)"));
  parser.addHelpOption();
  const QCommandLineOption shotOpt(
      QStringLiteral("screenshot"),
      QStringLiteral("逐页截图存入目录后退出"), QStringLiteral("dir"));
  const QCommandLineOption pageOpt(QStringLiteral("page"),
                                   QStringLiteral("启动页 0-5"),
                                   QStringLiteral("n"), QStringLiteral("0"));
  const QCommandLineOption dataOpt(QStringLiteral("data-dir"),
                                   QStringLiteral("llcore 数据目录"),
                                   QStringLiteral("dir"));
  const QCommandLineOption demoOpt(
      QStringLiteral("demo"),
      QStringLiteral("演示数据模式(默认从 llcore 拉真数据)"));
  const QCommandLineOption selftestOpt(
      QStringLiteral("selftest-send"),
      QStringLiteral("开发自测:启动后在消息页发送一条文本"),
      QStringLiteral("text"));
  const QCommandLineOption nameOpt(
      QStringLiteral("device-name"), QStringLiteral("本机设备名(首次创建身份时)"),
      QStringLiteral("name"), QStringLiteral("这台电脑"));
  const QCommandLineOption grpcOpt(
      QStringLiteral("grpc-port"), QStringLiteral("gRPC 监听端口(0=系统分配)"),
      QStringLiteral("port"), QStringLiteral("47520"));
  const QCommandLineOption discOpt(
      QStringLiteral("discovery-port"), QStringLiteral("UDP 发现端口"),
      QStringLiteral("port"), QStringLiteral("47521"));
  const QCommandLineOption targetOpt(
      QStringLiteral("discovery-target"),
      QStringLiteral("发现手动目标 host:port(可重复,同机双实例测试)"),
      QStringLiteral("host:port"));
  const QCommandLineOption autoAcceptOpt(
      QStringLiteral("auto-accept-pair"),
      QStringLiteral("开发自测:自动同意配对请求"));
  const QCommandLineOption pairNameOpt(
      QStringLiteral("selftest-pair-name"),
      QStringLiteral("开发自测:发现到该名字的设备即发起配对"),
      QStringLiteral("name"));
  const QCommandLineOption rvOpt(
      QStringLiteral("rendezvous-url"),
      QStringLiteral("中转服务器 ws(s):// URL(覆盖设置页保存值,不持久化)"),
      QStringLiteral("url"));
  const QCommandLineOption selftestFileOpt(
      QStringLiteral("selftest-send-file"),
      QStringLiteral("开发自测:启动后在消息页发送一个文件"),
      QStringLiteral("path"));
  const QCommandLineOption selftestRvOpt(
      QStringLiteral("selftest-rendezvous-url"),
      QStringLiteral("开发自测:等价设置页保存中转 URL 并重启连接"),
      QStringLiteral("url"));
  const QCommandLineOption selftestRemoteOpt(
      QStringLiteral("selftest-remote-request"),
      QStringLiteral("开发自测:向该名字的设备发起协助申请"),
      QStringLiteral("name"));
  parser.addOption(shotOpt);
  parser.addOption(pageOpt);
  parser.addOption(dataOpt);
  parser.addOption(demoOpt);
  parser.addOption(selftestOpt);
  parser.addOption(nameOpt);
  parser.addOption(grpcOpt);
  parser.addOption(discOpt);
  parser.addOption(targetOpt);
  parser.addOption(autoAcceptOpt);
  parser.addOption(pairNameOpt);
  parser.addOption(rvOpt);
  parser.addOption(selftestFileOpt);
  parser.addOption(selftestRvOpt);
  parser.addOption(selftestRemoteOpt);
  parser.process(app);

  const QString dataDir =
      parser.isSet(dataOpt)
          ? parser.value(dataOpt)
          : QStandardPaths::writableLocation(QStandardPaths::AppDataLocation);

  Engine engine;
  QString engineError;
  Engine::TransportOptions transport;
  transport.grpcPort = parser.value(grpcOpt).toInt();
  transport.discoveryPort = parser.value(discOpt).toInt();
  transport.discoveryTargets = parser.values(targetOpt);
  // 中转 URL:设置页保存值(QSettings)为默认,命令行可覆盖。
  // 从未保存过时预填官方中转(与移动壳一致);用户主动清空
  // 保存后尊重空值(rendezvous/initialized 标记区分)。
  {
    QSettings settings;
    if (settings.value(QStringLiteral("rendezvous/initialized")).toBool() ||
        settings.contains(QStringLiteral("rendezvous/url"))) {
      transport.rendezvousUrl =
          settings.value(QStringLiteral("rendezvous/url")).toString();
    } else {
      transport.rendezvousUrl =
          QStringLiteral("wss://littlelaw.joywiki.cc:9443/ws");
    }
  }
  if (parser.isSet(rvOpt))
    transport.rendezvousUrl = parser.value(rvOpt);
  // 文件保险库默认关(明文原名),设置页显式开启才加密。
  transport.encryptFilesAtRest =
      QSettings().value(QStringLiteral("vault/encryptFilesAtRest"), false)
          .toBool();
  const bool ok = engine.open(dataDir, parser.value(nameOpt),
                              QSysInfo::prettyProductName(), &engineError,
                              transport);
  if (ok) {
    const QJsonObject info = engine.info();
    std::printf("llcore connected: abi=v%u deviceId=%s deviceName=%s "
                "fingerprint=%s dataDir=%s transportRunning=%d "
                "grpcPort=%d discoveryPort=%d\n",
                engine.abiVersion(),
                qPrintable(info.value("deviceId").toString()),
                qPrintable(info.value("deviceName").toString()),
                qPrintable(info.value("fingerprint").toString()),
                qPrintable(info.value("dataDir").toString()),
                info.value("transportRunning").toBool() ? 1 : 0,
                info.value("grpcPort").toInt(-1),
                info.value("discoveryPort").toInt(-1));
    std::printf("rendezvousUrl=%s rendezvousConnected=%d\n",
                transport.rendezvousUrl.isEmpty()
                    ? "(none)"
                    : qPrintable(transport.rendezvousUrl),
                info.value("rendezvousConnected").toBool() ? 1 : 0);
    // 冒烟:再调两个只读方法,验证 JSON 分发通路。
    QString err;
    const QJsonObject peers =
        engine.call(QStringLiteral("store.allPeers"), {}, &err);
    const QJsonObject disc =
        engine.call(QStringLiteral("discovery.config"), {}, &err);
    std::printf("engine_call store.allPeers ok=%d discovery.config "
                "port=%d err=%s\n",
                peers.isEmpty() ? 0 : 1,
                disc.value("port").toInt(-1), qPrintable(err));
  } else {
    std::printf("llcore NOT connected: %s\n", qPrintable(engineError));
  }
  std::fflush(stdout);

  MainWindow window(&engine, engineError, parser.isSet(demoOpt));
  window.setAutoAcceptPair(parser.isSet(autoAcceptOpt));
  if (parser.isSet(pairNameOpt))
    window.setSelftestPairName(parser.value(pairNameOpt));
  window.showPage(parser.value(pageOpt).toInt());
  window.show();

  if (parser.isSet(selftestOpt)) {
    const QString text = parser.value(selftestOpt);
    QTimer::singleShot(300, &app, [&window, text] {
      const bool ok = window.selftestSend(text);
      std::printf("selftest-send %s\n", ok ? "ok" : "FAILED");
      std::fflush(stdout);
    });
  }
  if (parser.isSet(selftestFileOpt)) {
    const QString path = parser.value(selftestFileOpt);
    QTimer::singleShot(600, &app, [&window, path] {
      const bool ok = window.selftestSendFile(path);
      std::printf("selftest-send-file %s\n", ok ? "ok" : "FAILED");
      std::fflush(stdout);
    });
  }
  if (parser.isSet(selftestRemoteOpt)) {
    const QString name = parser.value(selftestRemoteOpt);
    QTimer::singleShot(900, &app, [&window, name] {
      const bool ok = window.selftestRemoteRequest(name);
      std::printf("selftest-remote-request %s\n",
                  ok ? "called" : "FAILED");
      std::fflush(stdout);
    });
  }
  if (parser.isSet(selftestRvOpt)) {
    const QString url = parser.value(selftestRvOpt);
    QTimer::singleShot(1200, &app, [&window, url] {
      const bool ok = window.selftestRendezvous(url);
      std::printf("selftest-rendezvous-url %s\n", ok ? "ok" : "FAILED");
      std::fflush(stdout);
    });
  }

  if (parser.isSet(shotOpt)) {
    const QString dir = parser.value(shotOpt);
    QDir().mkpath(dir);
    const QStringList names = {QStringLiteral("01-workbench"),
                               QStringLiteral("02-devices"),
                               QStringLiteral("03-messages"),
                               QStringLiteral("04-files"),
                               QStringLiteral("05-assist"),
                               QStringLiteral("06-settings")};
    auto *timer = new QTimer(&app);
    // names/dir 按值捕获:本作用域在 app.exec() 前结束,引用会悬空。
    QObject::connect(timer, &QTimer::timeout, &app,
                     [names, dir, &window, step = 0]() mutable {
      // 每张截图前重新切到目标页再截:等待期间自测定时器
      // (--selftest-remote-request/--selftest-rendezvous-url 等)
      // 会 showPage 到协助/设置页,只在启动时切一次第 0 页会让
      // 01-workbench 截成当时停留的页面(实测与 06-settings 相同)。
      window.showPage(step);
      QApplication::processEvents();
      const QString path =
          QDir(dir).filePath(names.at(step) + QStringLiteral(".png"));
      const bool saved = window.grab().save(path);
      std::printf("screenshot %s %s\n", saved ? "saved" : "FAILED",
                  qPrintable(path));
      std::fflush(stdout);
      ++step;
      if (step >= names.size()) {
        QApplication::quit();
        return;
      }
    });
    // 等发现/会话建立,在线状态入图后再逐页截。
    QTimer::singleShot(4000, &app, [timer] { timer->start(450); });
  }
  return app.exec();
}
