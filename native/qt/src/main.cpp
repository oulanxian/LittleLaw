#include <QApplication>
#include <QCommandLineParser>
#include <QDir>
#include <QFont>
#include <QIcon>
#include <QNetworkInterface>
#include <QPalette>
#include <QStyleFactory>
#include <QSettings>
#include <QStandardPaths>
#include <QSysInfo>
#include <QTimer>
#include <cstdio>
#include <cstring>
#ifndef _WIN32
#include <csignal>
#else
#define WIN32_LEAN_AND_MEAN
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#endif

#include "engine.h"
#include "mainwindow.h"

namespace {

// Windows GUI 子系统(WIN32_EXECUTABLE)下双击启动无终端窗口;
// 控制台改可选:--console 显式开控制台看日志,从终端带
// --help/--selftest-*/--screenshot 启动时附着父终端输出
// (CI 的 --help 冒烟靠这条),--demo 本身不带控制台。
// 必须在 QApplication/QCommandLineParser 之前做:parser 的
// --help 输出与 printf 日志都要落到附着好的 stdout 上。
void setupConsoleIfRequested(int argc, char *argv[]) {
#ifdef _WIN32
  bool wantConsole = false;   // --console:没父终端也新开一个
  bool attachParent = false;  // 终端型参数:有父终端才附着
  for (int i = 1; i < argc; ++i) {
    const char *arg = argv[i];
    if (std::strcmp(arg, "--console") == 0)
      wantConsole = true;
    else if (std::strcmp(arg, "--help") == 0 ||
             std::strcmp(arg, "-h") == 0 ||
             std::strncmp(arg, "--selftest", 10) == 0 ||
             std::strncmp(arg, "--screenshot", 12) == 0)
      attachParent = true;
  }
  if (!wantConsole && !attachParent)
    return;
  if (!AttachConsole(ATTACH_PARENT_PROCESS)) {
    if (!wantConsole)
      return; // 双击/快捷方式启动:保持无终端,不弹窗
    if (!AllocConsole())
      return;
  }
  // GUI 子系统进程的 stdio 默认指向 NUL,附着后要重绑 CONOUT$。
  std::freopen("CONOUT$", "w", stdout);
  std::freopen("CONOUT$", "w", stderr);
  std::freopen("CONIN$", "r", stdin);
  SetConsoleOutputCP(CP_UTF8);
  SetConsoleCP(CP_UTF8);
#else
  Q_UNUSED(argc);
  Q_UNUSED(argv);
#endif
}

// 每个已启用网卡的定向广播地址 -> 发现额外目标("广播IP:端口")。
// 内核 Windows 侧 local_ipv4_addresses 只取默认路由源地址
// (无 getifaddrs 等价枚举,HOSTNAME 环境变量 Windows 通常没有),
// 默认路由走 VPN/虚拟网卡或无外网时广播/扫描范围就落空,
// 表现为「Windows 发现不了 iOS」。壳侧用 QNetworkInterface
// 枚举全部网卡广播地址补进 discoveryTargets:内核 announce
// 对每个目标各发一份宣告,发送 socket 未绑源地址,定向广播
// 会按路由从对应网卡出。重复宣告由内核 tracker 去重。
QStringList interfaceBroadcastTargets(int discoveryPort) {
  QStringList out;
  for (const QNetworkInterface &iface :
       QNetworkInterface::allInterfaces()) {
    const auto flags = iface.flags();
    if (!(flags & QNetworkInterface::IsUp) ||
        !(flags & QNetworkInterface::IsRunning) ||
        (flags & QNetworkInterface::IsLoopBack))
      continue;
    for (const QNetworkAddressEntry &entry : iface.addressEntries()) {
      const QHostAddress broadcast = entry.broadcast();
      if (broadcast.protocol() != QAbstractSocket::IPv4Protocol ||
          broadcast.isNull())
        continue;
      const QString target =
          QStringLiteral("%1:%2").arg(broadcast.toString()).arg(discoveryPort);
      if (!out.contains(target))
        out.push_back(target);
    }
  }
  const QString limited =
      QStringLiteral("255.255.255.255:%1").arg(discoveryPort);
  if (!out.contains(limited))
    out.push_back(limited);
  return out;
}

} // namespace

int main(int argc, char *argv[]) {
#ifndef _WIN32
  // 内核中转/会话线程向已断开的 socket 写会触发 SIGPIPE,
  // 默认动作杀进程(实测连 wss 中转 exit=141);忽略后 write
  // 返回 EPIPE,由内核自己的重连逻辑处理。
  std::signal(SIGPIPE, SIG_IGN);
#endif
  setupConsoleIfRequested(argc, argv);
  // Windows 125%/150% 分数缩放:PassThrough 按真实比例缩放,
  // 不取整到 100%/200% 造成界面发虚/忽大忽小(对齐 iOS 的
  // 连续缩放观感);须在 QApplication 创建前设置。
  QGuiApplication::setHighDpiScaleFactorRoundingPolicy(
      Qt::HighDpiScaleFactorRoundingPolicy::PassThrough);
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
  // 字体栈:Windows 中文走微软雅黑 UI、西文/数字走 Segoe UI
  // Variable(Win11 系统字体,缺失时自动回退 Segoe UI),
  // Linux/macOS 各走系统中文。
  QFont font;
  font.setFamilies({QStringLiteral("Microsoft YaHei UI"),
                    QStringLiteral("Segoe UI Variable Text"),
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
  const QCommandLineOption consoleOpt(
      QStringLiteral("console"),
      QStringLiteral("打开控制台窗口看日志(Windows GUI 子系统下"
                     "默认无终端;可与 --demo 同用)"));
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
  parser.addOption(consoleOpt);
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
  // 补每网卡定向广播目标(见 interfaceBroadcastTargets:内核
  // Windows 侧只认默认路由地址,多网卡/VPN 时发现落空)。
  // 手动目标在前,广播目标去重追加;同机双实例自测传了手动
  // 目标也照补,宣告多发几份由内核去重,不影响配对。
  for (const QString &target :
       interfaceBroadcastTargets(transport.discoveryPort))
    if (!transport.discoveryTargets.contains(target))
      transport.discoveryTargets.push_back(target);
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
        window.saveDemoInvite(QDir(dir).filePath(QStringLiteral("07-invite.png")));
        window.saveDemoSharing(QDir(dir).filePath(QStringLiteral("08-sharing.png")));
        QApplication::quit();
        return;
      }
    });
    // 等发现/会话建立,在线状态入图后再逐页截。
    QTimer::singleShot(4000, &app, [timer] { timer->start(450); });
  }
  return app.exec();
}
