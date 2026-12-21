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
  (硬编失败 → 软 VP9 → 软 VP8 回退链);
  `with_vpx_soft` 把 libvpx 软档并入能力表。
- `vpx`:libvpx VP8/VP9 **真软编/软解**(运行时 dlopen
  系统/打包库,`LL_VPX_LIBRARY` 可指路径,零链接期依赖,
  缺库时探针返回 None、回退链跳过软档)。`VpxEncoder`
  实现 llcore `VideoEncoder`,`build_fallback_encoder`
  把链上软 VP9/VP8 档实例化注入 `FallbackEncoder`;
  `measure_sw_perf` 真编码实测性能门。`video_track` 含
  VP8/VP9 RTP depacketizer(剥描述符、按 marker 重组、
  丢包整帧丢弃计数),接收侧可直达 `VpxDecoder`。
  实测:`cargo run --release -p llwebrtc --example
  vpx_bench`;loopback 见 `tests/vpx_loopback.rs`
  (DataChannel 信封 + 真 WebRTC 视频轨两条路,解码
  尺寸/像素 MAD 校验)。
- `ffi`(3.1.0):llrtc C ABI,头文件 `include/llrtc.h`,
  本 crate 产出 cdylib/staticlib 供四端壳接入。config
  JSON 建 peer(sendVideoCodec 排 SDP 第一、音频恒
  PCMU PT0、DataChannel ll-input 可靠有序 +
  ll-pointer 无序不重传,offerer 建、answerer 收);
  SDP/ICE trickle 经返回值与事件 JSON 交壳搬运;
  H264/VP8/VP9 编码样本收发(接收侧 depacketize:
  H264 FU-A/STAP-A/单 NAL 重组 Annex-B、VP8/VP9 剥
  描述符),I420 经 libvpx 软编 VP8/VP9 上轨,
  decodeVp8 时软解出 I420;PCM16 音频内部重采样
  8k mu-law 进 PCMU 轨、接收反向。回调在每 peer
  专用线程串行派发,壳可在回调里调本 ABI(同 peer
  close/free 除外)。loopback 见 `tests/ffi_loopback.rs`
  (ICE-TCP trickle 全流程)。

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

- webrtc-rs **不含编解码器**:软 VP8/VP9 编解码已由
  `vpx` 模块的 libvpx 提供(Linux 本机 1.14.0 实测;
  macOS/Windows dlopen 路径未验证,移动端不用本模块)。
  硬编与 H264/AV1 软编仍是平台层的事,经 llcore
  `FallbackEncoder` 链注入;H264 FU-A/STAP-A depayload
  重组已做(`H264Depacketizer`),AV1 OBU 重组未做。
  选型理由(为何不用 vpx-encode/env-libvpx-sys
  链接期绑定、openh264/rav1e 为何不作第一条链)见
  `src/vpx.rs` 模块头。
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
  llrtc C ABI 同样无 PLI 事件(契约未定义),壳应周期发
  关键帧或在 connected/track 事件时发;音频只协商 PCMU,
  对端只 offer Opus 时音频 m-line 被拒绝。
