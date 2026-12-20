//! llwebrtc:LittleLaw 真 WebRTC 媒体接缝(webrtc-rs)。
//!
//! 定位:独立可选 crate。llcore 保持 sans-IO + 自研
//! executor,不依赖本 crate;需要真 PeerConnection 的壳
//! (桌面/Qt 等)引入本 crate,拿到:
//! - [`LlPeer`]:PeerConnection 同步门面(SDP/ICE 信令
//!   仍由 llcore webrtc_bridge 状态机搬运);
//! - [`WebRtcDataChannel`]:`llcore::remote_pipeline::
//!   DataChannel` trait 的真实现(键鼠/媒体骨架通道);
//! - [`VideoTrackWriter`]:协商 codec 码流帧 → RTP 视频轨
//!   sample writer;[`RemoteVideoTrack`] 为接收侧接缝;
//! - [`capability`]:webrtc-rs 实际支持集 ∩ 平台编解码
//!   能力 → llcore negotiate_codec/encoder_chain。
//!
//! 为什么不进 llcore:webrtc 0.21 本体约 0.5MB 源码、
//! 依赖 rtc 全家桶(ICE/DTLS/SCTP/SRTP/RTP/SDP/mDNS/TURN,
//! 含 ring 加密与 rcgen 证书生成),且 async driver 需要
//! 运行时(tokio/smol 可选,本 crate 用 tokio)。塞进
//! llcore 会让所有端(含移动端静态库)背上这套体积与
//! 运行时,与 llcore"只借 tokio io trait、执行器自研"
//! 的既定口径冲突。隔离在本 crate 后,tokio 只活在本
//! crate 的运行时线程里(见 [`runtime`])。
//!
//! 诚实边界:
//! - webrtc-rs 不含编解码器:编码仍是平台硬编/软编
//!   (llcore FallbackEncoder 链),解码与 depayload 重组
//!   仍是平台层的事,本 crate 只到 RTP payload。
//! - 入站 DataChannel 单消息上限 16KiB(webrtc-rs
//!   0.21.4),与 llcore 64KiB 分片帧的冲突见
//!   data_channel 模块说明,联调实测结论写在 README。
//! - 未做:simulcast、Insertable Streams、GCC 参数
//!   调优、TURN 凭据轮换、ICE restart 门面。

pub mod capability;
pub mod data_channel;
pub mod peer;
pub mod runtime;
pub mod video_track;

pub use data_channel::WebRtcDataChannel;
pub use peer::{LlPeer, LlPeerConfig};
pub use runtime::WebRtcRuntime;
pub use video_track::{RemoteVideoTrack, VideoTrackWriter};

/// 依赖的 webrtc-rs 版本(与 Cargo.toml 锁步,报告用)。
pub const WEBRTC_RS_VERSION: &str = "0.21";
