#pragma once
// 页面数据结构:真数据与演示数据共用同一形状。
// 真数据由 MainWindow::loadData() 从 llcore 填充(store.allPeers /
// store.conversationSummaries / store.listFileMessages / sync.linkKind /
// pairing.pinFor / engine.info);下方 demo*() 仅在显式 --demo 时使用,
// 默认与内核连接失败时都走真数据/真实空状态,不拿演示数据冒充。
#include <QString>
#include <QVector>

struct Device {
  QString name, platform, model, link; // link: 直连/中继/离线
  bool online = false;
  bool mine = false;
  int battery = -1; // -1 不显示(真数据暂无电量来源)
  int storage = -1; // 百分比,-1 不显示
  QString lastSeen, address, safetyCode, fingerprint;
  QString deviceId;  // 真数据:peer.deviceId
  QString pairedAt;  // 真数据:peer.pairedAtMs 格式化
  // 内核契约连接模式:route=lan|p2p|relay|offline,
  // routeLabel 为内核文案(优先原样展示);旧内核缺失时由
  // linkKind 兜底推导,见 loadRealData。
  QString route, routeLabel;
  bool viewOnly() const {
    return platform.compare(QStringLiteral("ios"), Qt::CaseInsensitive) == 0 ||
           platform.compare(QStringLiteral("ipados"), Qt::CaseInsensitive) == 0;
  }
  QString routeText() const {
    if (!routeLabel.isEmpty())
      return routeLabel;
    if (route == QStringLiteral("lan"))
      return QStringLiteral("局域网直连");
    if (route == QStringLiteral("p2p"))
      return QStringLiteral("P2P直连");
    if (route == QStringLiteral("relay"))
      return QStringLiteral("中继");
    if (route == QStringLiteral("offline"))
      return QStringLiteral("离线排队");
    return link;
  }
};

struct Conversation {
  QString name, preview, time;
  int unread = 0;
  bool group = false;
  QString convId;  // 真数据:summary.convId("g:<groupId>" 或 "a:b")
  QString peerId;  // 私聊对端 deviceId;群聊为空
  QString groupId; // 群聊 groupId;私聊为空
  qint64 atMs = 0; // 最后一条消息时间(排序用)
};

struct ChatMsg {
  bool mine = false;
  QString text, time;
  QString fileName; // 非空为文件气泡
  QString fileMeta;
  QString senderName; // 群聊里对方昵称(私聊为空)
  QString msgId;      // 真数据:message.id(编辑/删除/反应/重发)
  QString senderId;
  qint64 kind = 0;
  qint64 sendState = 0;
  QString fileId, filePath;
  QString stateText;  // 我方发送状态:已送达/发送中/已排队待投递/发送失败
  bool system = false; // kind=5 本地系统提示,居中弱化显示
  qint64 fileSize = -1;
  qint64 fileState = 0;
  bool isMedia() const { return kind == 1 || kind == 3; }
  bool isVideo() const { return kind == 3; }
};

// 全屏媒体预览项(聊天/文件页共用)。
struct MediaItem {
  QString name, path, peer, time, state, msgId, fileId, peerId;
  qint64 kind = 0; // 1 图片 3 视频
  qint64 size = -1;
  bool received = false;
  bool done = false;
  bool isVideo() const { return kind == 3; }
};

struct Transfer {
  QString fileName, peer, direction, state; // 待传输/传输中/已完成/失败
  int percent = -1; // -1 无进度数据,不画进度条(真数据暂无实时进度)
  QString size, speed, time;
  QString filePath; // 真数据:message.filePath(可空)
  QString msgId, fileId, peerId; // 接收/取消接收用
  bool received = false; // 接收方向
  bool done = false;     // fileState==3
};

// 局域网发现到的设备(discovery.current 真数据,transport 真启动)。
struct Discovered {
  QString deviceId, name, host, fingerprint;
  int port = 0;      // 对端 gRPC 端口
  bool paired = false;
};

// 待处理的配对请求(pairing.pendingRequests 真数据)。
struct PendingPairing {
  QString requestId, requesterName, pin, host;
};

inline QVector<Device> demoDevices() {
  return {
      {"我的 iPhone", "iOS", "iPhone 18 Pro Max", "直连", true, true, 82, 61,
       "刚刚", "192.168.1.23", "483 920 175", "9f2c…a41b", "demo-iphone", "", "lan", "局域网直连"},
      {"书房台式机", "Windows", "DESKTOP-7K2", "直连", true, true, -1, 44,
       "刚刚", "192.168.1.40", "716 204 893", "51de…08c7", "demo-desktop", "", "lan", "局域网直连"},
      {"MacBook Air", "macOS", "M3 · 13 寸", "中继", true, true, 67, 73,
       "2 分钟前", "经中继节点", "208 661 540", "c8a0…3f19", "demo-mac", "", "relay", "中继"},
      {"林澈的手机", "Android", "Pixel 9", "中继", true, false, 54, -1,
       "5 分钟前", "经中继节点", "935 118 266", "77b4…e902", "demo-pixel", "", "p2p", "P2P直连"},
      {"旧安卓机", "Android", "Redmi Note 11", "离线", false, true, 31, 88,
       "昨天 22:14", "—", "640 387 921", "2d6f…b558", "demo-old", "", "offline", "离线排队"},
  };
}

inline QVector<Conversation> demoConversations() {
  return {
      {"林澈", "文件收到了,剪贴板也同步过来了", "09:42", 2, false},
      {"苏小满", "[图片] 阳台的花开了", "09:15", 0, false},
      {"家里三台", "台式机:备份完成了", "昨天", 0, true},
      {"书房台式机", "剪贴板:会议链接已同步", "昨天", 0, false},
      {"妈妈", "语音通话 · 12 分钟", "周一", 0, false},
  };
}

inline QVector<ChatMsg> demoChat(const QString &name) {
  if (name == QStringLiteral("苏小满"))
    return {{false, "在吗,上次那个安装包还有吗", "09:02", {}, {}},
            {true, "有,我从台式机上发你", "09:05", {}, {}},
            {true, "", "09:05", "LittleLaw-2.6.36.apk", "38.4 MB · 已送达"},
            {false, "[图片] 阳台的花开了", "09:15", {}, {}}};
  if (name == QStringLiteral("家里三台"))
    return {{false, "今晚把照片备份到台式机吧", "昨天 21:03", {}, {}},
            {true, "好,我开着传输", "昨天 21:05", {}, {}},
            {false, "台式机:备份完成了", "昨天 21:47", {}, {}}};
  return {{false, "你电脑上那个设计稿,发我一份", "09:31", {}, {}},
          {true, "稍等,正在传,局域网直连很快", "09:33", {}, {}},
          {true, "", "09:33", "新版界面设计稿.zip", "126 MB · 直连传输"},
          {false, "文件收到了,剪贴板也同步过来了", "09:42", {}, {}},
          {false, "下午我申请协助你看一下设置", "09:42", {}, {}}};
}

inline QVector<Transfer> demoTransfers() {
  return {
      {"新版界面设计稿.zip", "林澈的手机", "发送", "进行中", 68, "126 MB",
       "18.2 MB/s", "剩余约 3 秒"},
      {"旅行照片-精选.tar", "我的 iPhone", "接收", "进行中", 23, "1.84 GB",
       "中继 · 2.1 MB/s", "剩余约 11 分钟"},
      {"LittleLaw-2.6.36.apk", "苏小满", "发送", "已完成", 100, "38.4 MB",
       "", "09:05"},
      {"会议纪要-1220.pdf", "书房台式机", "接收", "已完成", 100, "2.3 MB",
       "", "昨天 18:20"},
      {"系统镜像.iso", "MacBook Air", "发送", "已暂停", 41, "4.62 GB", "",
       "昨天 16:02"},
  };
}
