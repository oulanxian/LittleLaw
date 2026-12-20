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

依赖:Qt 6 Widgets(qt6-base-dev)、CMake ≥ 3.16、C++17。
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
  facade 已落地,信令经中转加密通道真路由(transport 模式由
  内核 `Engine::send_signal` 直写中转 WS,outcome
  `transportRouted=true` 表示已交中转;未配置/未连接中转时
  排队且 `transportRouted=false` 如实标注)。画面媒体仍未接、
  不放假画面。
- 设置:身份真数据(`engine.info`:设备名/型号/ID/指纹/数据目录/
  保险库/ABI/已配对数)。中转服务器 URL 入口:校验(ws/wss+host)
  后存 QSettings 并重启 transport 生效,连接状态读
  `engine.info.rendezvousConnected`,启动自动加载保存值
  (`--rendezvous-url` 可临时覆盖)。皮肤只染背景氛围与我方气泡
  (薄荷汽水默认,可切换,暂未持久化);图标 QPainter 自绘线性,
  无背景、不跟皮肤变色。
- 空库:各页真实空状态(无大图标),发送框禁用。

## 未做(如实)

- 语音消息录音、通话、远控画面、剪贴板同步 UI 未接:
  远控信令已通(见上),画面媒体未接;其余按钮给出明确提示;
  剪贴板历史无 llcore 数据源,为空状态。
- 电量/存储无数据源,不显示;通知开关、皮肤选择暂为本机
  界面状态,未持久化;备份导出/导入、清理已收文件未接。
- 搜索框未接过滤。
