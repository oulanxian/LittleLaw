# LittleLaw Qt 桌面壳(Windows/Linux)

Qt6 Widgets 三栏桌面壳,原创信息架构:左导航(工作台/设备/消息/文件/协助/设置)
+ 中列列表 + 右详情。内核经 C ABI 直连 `llcore` 门面引擎
(`llcore_engine_create/call/close`,JSON 命令),见 `../llcore/include/llcore.h`。

## 构建运行

```sh
# 1. 先构建 Rust 内核
cd native && cargo build -p llcore

# 2. 构建 Qt 壳(链接 native/target/debug/libllcore.so)
cmake -S native/qt -B native/qt/build
cmake --build native/qt/build -j

# 3. 运行(默认真数据)
./native/qt/build/littlelaw-qt
./native/qt/build/littlelaw-qt --data-dir /tmp/ll-data   # 指定数据目录
./native/qt/build/littlelaw-qt --demo                   # 演示数据(状态栏标注)
./native/qt/build/littlelaw-qt --screenshot native/qt/screenshots  # 逐页截图后退出
./native/qt/build/littlelaw-qt --page 2                 # 启动页 0-5
./native/qt/build/littlelaw-qt --selftest-send "你好"   # 开发自测:消息页真发送一条
./native/qt/build/littlelaw-qt --selftest-send-file /tmp/a.txt  # 自测:附件真发送
./native/qt/build/littlelaw-qt --selftest-remote-request "林澈的手机"  # 自测:远控申请
./native/qt/build/littlelaw-qt --selftest-rendezvous-url "wss://relay.example.com/ws"  # 自测:存中转并重启
# 同机双实例互发现/配对自测(两终端各起一个):
./native/qt/build/littlelaw-qt --data-dir /tmp/ll-a --device-name A \
    --grpc-port 0 --discovery-port 47621 \
    --discovery-target 127.0.0.1:47622 --selftest-pair-name B
./native/qt/build/littlelaw-qt --data-dir /tmp/ll-b --device-name B \
    --grpc-port 0 --discovery-port 47622 \
    --discovery-target 127.0.0.1:47621 --auto-accept-pair
```

Windows 为 GUI 子系统(`WIN32_EXECUTABLE`):双击启动无终端窗口;
要看控制台日志加 `--console`(可与 `--demo` 同用),从终端带
`--help`/`--selftest-*`/`--screenshot` 启动会自动附着父终端输出。
Windows 发现不了 iOS 先看设备页「局域网发现」诊断:多半是
Defender 防火墙未放行 `littlelaw-qt.exe`(UDP 47521/TCP 47520,
专用+公用),诊断按钮可探端口监听状态并复制放行命令。

依赖:Qt 6 Widgets + Network(qt6-base-dev)、CMake ≥ 3.16、C++17。
Qt Multimedia 可选:构建时检测到才启用摄像头扫码(Windows 官方
Qt 包自带;Linux CI 的 qt6-base-dev 不带,此时扫码走图片导入/
粘贴引导码兜底,界面如实标注)。QR 编解码自研(src/qrcode.*,
编码 M 级 V1-15、解码四级纠错+透视采样+RS 纠错),不引入
zxing/zbar 系统库依赖。
release 内核用 `-DLLCORE_LIB=/path/to/libllcore.so` 覆盖。

造种子真数据验证(临时目录,勿指真实数据):

```sh
python3 native/qt/tools/seed_test_data.py --data-dir /tmp/ll-qt-seed
QT_QPA_PLATFORM=offscreen ./native/qt/build/littlelaw-qt \
    --data-dir /tmp/ll-qt-seed --screenshot /tmp/ll-qt-shots-seed
QT_QPA_PLATFORM=offscreen ./native/qt/build/littlelaw-qt \
    --data-dir /tmp/ll-qt-empty --screenshot /tmp/ll-qt-shots-empty  # 空库空状态
```

`screenshots/` 为种子真数据截图。

## 现状:transport 真启动 + 真数据接入(默认)

启动即以 transport 模式 `engine_create`:内核真节点随壳启动
(TLS/gRPC 服务端 47520、UDP 发现 47521 广播/监听、连出会话、
维护线程推进 transfer/pairing tick)。设备页显示局域网发现的
未配对设备并可直接发起配对;`engine.pollEvents` 1s 轮询驱动
刷新(新消息/在线变化/配对完成即更新,输入草稿保留);发送
真投递(直连/中继/离线排队上线补投)。

启动即 `engine_create`(数据目录默认 `~/.local/share/LittleLaw/LittleLaw`),
各页由 `MainWindow::loadData()` 从内核填充,状态栏标注数据来源
(真数据 / 演示数据(--demo) / 未连接 · 空状态)。内核连接失败时显示
真实空状态 + 失败原因,不以演示数据降级冒充;演示数据只在显式
`--demo` 时出现。

- 工作台:已配对设备数/在线数、设备卡(`store.allPeers` +
  `sync.linkKind`)、待处理(配对请求 `pairing.pendingRequests`、
  未读会话、未完成文件)、最近协作(`store.conversationSummaries`)。
- 设备:`store.allPeers` 全字段(平台/型号/地址/最近在线/配对时间),
  安全码走 `pairing.pinFor`,指纹为 `certFingerprint` 短显;
  解除配对走 `pairing.unpairLocal`(二次确认,异步通知对方)。
- 消息:会话列表 `store.conversationSummaries`(群名 `store.allGroups`,
  无消息的已配对设备/群补入口);气泡 `store.listMessages`
  (文本/图片/文件/视频/语音/系统提示,群聊带发送者名);
  发送框接通 `sync.sendText` / `sync.sendGroupText`:本地落库后
  按 outcome 如实显示发送状态(已送达/发送中/已排队待投递/发送失败/
  对方已读),失败保留输入并报错,不假装已送达。附件/图片按钮
  文件多选后逐个 `transfer.sendFile{peerId|groupId,path,caption}`
  (输入框文字作第一份说明),成功刷新气泡/文件页,失败汇总弹窗;
  语音按钮如实提示录音未接。
- 文件:`store.listFileMessages` + `store.fileStorageStats`
  (方向/对方/大小/fileState;无实时进度来源,不编百分比;
  本机有 filePath 时可打开所在文件夹)。
- 协助:待确认配对请求真数据,确认/拒绝走 `pairing.respond`
  (真节点回送对方);申请目标为已配对设备。远控发起/接受/拒绝/
  断开/键鼠按约定形状真调用 `remote.request/respond/end/sendInput`
  (权限开关随 payload 发出),授权弹窗与状态日志齐备;`remote.*`
  facade 已落地,信令经中转加密通道真路由。主控独立横屏
  窗口显示对方画面(只走 WebRTC:VP8 软解 I420/
  Windows MF H264 硬解;建连/失败诊断上屏,无 JPEG
  回退),键鼠/滚轮优先 DataChannel 回退
  `remote.sendInput`;被控独立状态窗,QScreen 截屏
  I420 经 WebRTC 上行(Windows MF H264 编码:硬件 MFT
  优先/CMS 软件兜底,与 iOS 主控对齐,不依赖 libvpx;
  Linux libvpx VP8 软编;编码/协商失败明确诊断报错;
  Wayland 拒绝截屏时
  如实报错),输入注入 Windows SendInput/Linux XTest;
  通话媒体(Qt Multimedia 可用时)PCM16 16k + 摄像头
  H264(Windows)/VP8(Linux)经 WebRTC,8 秒未连通回退
  `call.sendMediaFrame`
  JPEG/PCM,构建未带 Multimedia 时如实标注不可用。
  公网临时
  协助(`remote.public*`:开启发码/刷新验证码/接受拒绝/关闭 +
  ID+验证码申请)已接。
- 设置:身份真数据(`engine.info`:设备名/型号/ID/指纹/数据目录/
  保险库/ABI/已配对数)。中转服务器 URL 入口:校验(ws/wss+host)
  后存 QSettings 并重启 transport 生效,连接状态读
  `engine.info.rendezvousConnected`,启动自动加载保存值
  (`--rendezvous-url` 可临时覆盖)。皮肤只染背景氛围与我方气泡
  (薄荷汽水默认,可切换,QSettings 持久化);图标 QPainter 自绘线性,
  无背景、不跟皮肤变色。
- 空库:各页真实空状态(无大图标),发送框禁用。

## 未做(如实)

- 扫码配对已接:摄像头(Qt Multimedia 可选)/图片导入/粘贴
  引导码三路 + LLQ3 分片重组 + 我的二维码分片轮播 + 手动
  IP 配对,流程与移动壳一致(offer/answer、中转/直连回传、
  应答码兜底)。通话已接约定 `call.*` facade(语音/视频/
  挂断/来电弹窗);备份/恢复已接(LLBK 口令加密,与移动版
  同格式,停引擎打包、校验后快照回滚恢复);通知开关
  QSettings 持久化并经系统托盘弹出(无托盘环境如实不弹);
  设备/会话/文件搜索框真过滤,消息内容可全文搜索;群
  创建/改名/退群/解散、消息编辑/删除/反应/重发(右键菜单)、
  文件打开/接收/取消/清理已收文件均已接 facade。
- 语音消息录音未接(按钮如实提示,可发音频文件);剪贴板
  历史无 llcore 数据源,为空状态(同步到设备/群已接);
  本地 API 内核尚无 `localApi.*` 入口,设置页如实说明
  不可用,不放假开关;电量/存储无数据源,不显示。
