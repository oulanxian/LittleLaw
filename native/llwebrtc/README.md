# llwebrtc — 真 WebRTC 媒体接缝(webrtc-rs)

独立可选 crate:llcore 不依赖它,内核 cdylib/staticlib 不链接
webrtc/tokio 运行时。只有需要真 PeerConnection 的壳才引入。

## 提供什么

- `LlPeer`:PeerConnection 同步门面。SDP/ICE 信令进出为字符串/
  结构体,由 llcore `webrtc_bridge` 状态机经现有信令通道搬运。
- `WebRtcDataChannel`:实现 llcore
  `remote_pipeline::DataChannel` trait(媒体/键鼠可靠/指针三类
  配置直接映射 `RTCDataChannelInit`)。发送背压:构建时设
  send-buffer limit(默认 2MiB),`try_send` 超限立即报错;
  `buffered_amount` = webrtc-rs `outstanding_bytes`。
- `VideoTrackWriter`:协商 codec 的 `EncodedFrame` →
  `TrackLocalStaticSample` sample writer → RTP。
  codec 不符/原始帧拒上轨。`RemoteVideoTrack` 给出 RTP
  payload 队列(接收接缝)。
- `capability`:webrtc-rs 实际支持集 ∩ 平台编解码能力 →
  llcore `negotiate_codec` / `encoder_chain`
  (硬编失败 → 软 VP9 → 软 VP8 回退链)。

## 依赖评估(2026-12-20 核查 crates.io + 源码包)

- webrtc 0.21.4(2026-12-14 发布),MIT/Apache-2.0,edition 2024
  (rustc ≥ 1.85)。本体 .crate 500,703 B;核心 sans-IO 协议栈在
  `rtc` 0.21.4(ICE/DTLS/SCTP/SRTP/RTP/SDP/mDNS/TURN 子 crate
  全家桶,.crate 7.77MB 含测试/示例)。
- API 已与经典 0.14 大改:async `PeerConnection` trait +
  `PeerConnectionBuilder` + 事件 handler trait;DataChannel 为
  `poll()` 事件流 + `try_send` 背压;视频轨
  `TrackLocalStaticSample::sample_writer(ssrc, pt).write_sample`。
- 运行时可插拔:`runtime-tokio`(默认)/`runtime-smol`/
  `runtime-mock`,或自备 `Runtime` trait 实现。本 crate 用
  tokio,隔离在自己的运行时线程;llcore 自研 executor 不受影响。
- 加密 provider:`crypto-ring`(默认)或 `crypto-aws-lc-rs`;
  证书生成 rcgen。注意 ring 与 llcore 既有 rustls-ring 同源,
  无新密码学算法自研。
- 平台:纯 Rust + socket2/quinn-udp,桌面三平台可编;移动端
  不建议用(体积/运行时),继续平台 WebRTC 栈实现同一接缝。

## 诚实边界

- webrtc-rs **不含编解码器**:编码是平台硬编/软编(llcore
  `FallbackEncoder` 链;纯 Rust 无成熟 VP8/VP9 编码器,软编靠
  libvpx 打包或 Android 系统软件编码器),解码与 depayload
  重组在平台层,本 crate 接收侧只到 RTP payload。
- loopback 测试在本机沙箱走 **ICE-TCP**(沙箱防火墙拦 UDP
  发送,bind 可、send EPERM):DataChannel 三类通道互发、
  64KiB 整帧、VP8/H264 sample → 对端 RTP payload 均实测通过。
  **UDP 路径未在本机验证**,需真机/普通网络复测;门面同一套,
  `LlPeerConfig.udp_addr` 默认开。
- 入站 DataChannel:webrtc-rs 文档写单消息上限 16KiB,但
  SDP 协商 `max-message-size:65536`,实测 64KiB 整帧可达。
  与浏览器对端互通时建议分片上限降到 16KiB 求稳。
- 未做:simulcast、Insertable Streams、GCC 参数调优、
  TURN 凭据轮换、ICE restart 门面、RTCP PLI → 强制关键帧
  的自动联动(调用方需把 PLI 接到编码器 force_keyframe)。
