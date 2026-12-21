//! PeerConnection 同步门面:信令(SDP/ICE)进出为普通
//! 字符串/结构体,由 llcore `webrtc_bridge` 状态机经现有
//! 信令通道搬运;本层只管真 PeerConnection 的建立与
//! DataChannel/视频轨的创建。
//!
//! 全部方法是同步桥接(block_on),不要在本 crate 运行时
//! 线程里调用(见 runtime 模块)。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use llcore::error::{Error, Result};
use llcore::remote_media::VideoCodec;
use llcore::remote_pipeline::DataChannelConfig;
use rtc::data_channel::RTCDataChannelInit;
use webrtc::data_channel::DataChannel as WrtcDataChannel;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_remote::TrackRemote;
use webrtc::peer_connection::{
    register_default_interceptors, MediaEngine, PeerConnection, PeerConnectionBuilder,
    PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceCandidateInit, RTCIceGatheringState,
    RTCIceServer, RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription,
    Registry,
};

use crate::data_channel::WebRtcDataChannel;
use crate::runtime::WebRtcRuntime;
use crate::video_track::{make_video_track, RemoteVideoTrack, VideoTrackWriter};

/// Peer 构建配置。
#[derive(Debug, Clone)]
pub struct LlPeerConfig {
    /// STUN/TURN URL 列表(空 = 只用 host candidate,
    /// 局域网/loopback 联调)。TURN 凭据走 RTCIceServer
    /// 的 username/credential 时用 `ice_servers` 字段。
    pub ice_server_urls: Vec<String>,
    pub ice_servers: Vec<RTCIceServer>,
    /// 本地 UDP 绑定地址。默认 `0.0.0.0:0`(全接口随机口);
    /// loopback 测试用 `127.0.0.1:0`。None = 不绑 UDP
    /// (纯 ICE-TCP,UDP 被防火墙拦的环境用)。
    pub udp_addr: Option<String>,
    /// 本地 ICE-TCP 监听地址,None = 不开。生产默认关
    /// (UDP 为主),TCP 只作受限网络兜底。
    pub tcp_addr: Option<String>,
    /// 每 DataChannel 发送缓冲上限(背压):超限 try_send
    /// 立即报错。默认 2MiB,与 llcore BackpressureConfig
    /// 硬上限同口径。
    pub data_channel_send_buffer_limit: usize,
}

impl Default for LlPeerConfig {
    fn default() -> Self {
        LlPeerConfig {
            ice_server_urls: Vec::new(),
            ice_servers: Vec::new(),
            udp_addr: Some("0.0.0.0:0".to_string()),
            tcp_addr: None,
            data_channel_send_buffer_limit: 2 * 1024 * 1024,
        }
    }
}

#[derive(Default)]
struct HandlerState {
    ice_candidates: Mutex<Vec<RTCIceCandidateInit>>,
    gathering_complete: AtomicBool,
    connection_state: Mutex<String>,
    data_channels: Mutex<Vec<Arc<dyn WrtcDataChannel>>>,
    remote_tracks: Mutex<Vec<Arc<dyn TrackRemote>>>,
}

struct Handler {
    state: Arc<HandlerState>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            self.state.ice_candidates.lock().unwrap().push(init);
        }
    }
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.state.gathering_complete.store(true, Ordering::SeqCst);
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        *self.state.connection_state.lock().unwrap() = format!("{state}");
    }
    async fn on_data_channel(&self, data_channel: Arc<dyn WrtcDataChannel>) {
        self.state.data_channels.lock().unwrap().push(data_channel);
    }
    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        self.state.remote_tracks.lock().unwrap().push(track);
    }
}

/// 一个真 PeerConnection(同步门面)。
pub struct LlPeer {
    pc: Arc<dyn PeerConnection>,
    runtime: WebRtcRuntime,
    state: Arc<HandlerState>,
}

fn map_err<T>(r: std::result::Result<T, webrtc::error::Error>) -> Result<T> {
    r.map_err(|e| Error::Io(format!("webrtc: {e}")))
}

impl LlPeer {
    pub fn new(runtime: WebRtcRuntime, config: LlPeerConfig) -> Result<Self> {
        let state = Arc::new(HandlerState::default());
        let handler = Arc::new(Handler {
            state: state.clone(),
        });
        let pc = runtime.block_on(async move {
            let mut media_engine = MediaEngine::default();
            media_engine.register_default_codecs()?;
            let registry = register_default_interceptors(Registry::new(), &mut media_engine)?;
            let mut ice_servers = config.ice_servers.clone();
            for url in &config.ice_server_urls {
                ice_servers.push(RTCIceServer {
                    urls: vec![url.clone()],
                    ..Default::default()
                });
            }
            let rtc_config = RTCConfigurationBuilder::new()
                .with_ice_servers(ice_servers)
                .build();
            let mut builder = PeerConnectionBuilder::new()
                .with_configuration(rtc_config)
                .with_media_engine(media_engine)
                .with_interceptor_registry(registry)
                .with_handler(handler)
                .with_data_channel_send_buffer_limit(config.data_channel_send_buffer_limit);
            if let Some(addr) = &config.udp_addr {
                builder = builder.with_udp_addrs(vec![addr.clone()]);
            } else {
                builder = builder.with_udp_addrs(Vec::<String>::new());
            }
            if let Some(addr) = &config.tcp_addr {
                builder = builder.with_tcp_addrs(vec![addr.clone()]);
            }
            builder.build().await
        });
        let pc = map_err(pc)?;
        Ok(LlPeer {
            pc: Arc::new(pc),
            runtime,
            state,
        })
    }

    /// 按 llcore DataChannelConfig 创建通道(媒体/键鼠
    /// 可靠/指针三类配置直接映射 RTCDataChannelInit)。
    pub fn create_data_channel(&self, config: DataChannelConfig) -> Result<WebRtcDataChannel> {
        let init = RTCDataChannelInit {
            ordered: config.ordered,
            max_packet_life_time: config.max_packet_life_time_ms,
            max_retransmits: config.max_retransmits,
            ..Default::default()
        };
        let pc = self.pc.clone();
        let label = config.label.clone();
        let dc = map_err(
            self.runtime
                .block_on(async move { pc.create_data_channel(&label, Some(init)).await }),
        )?;
        Ok(WebRtcDataChannel::wrap(config, dc, self.runtime.clone()))
    }

    /// 添加视频轨(协商 codec),返回写入器。应在
    /// create_offer/answer 之前调用。
    pub fn add_video_track(&self, codec: VideoCodec) -> Result<VideoTrackWriter> {
        let (track, ssrc) = map_err(make_video_track(codec))?;
        let pc = self.pc.clone();
        let track_dyn = track.clone() as Arc<dyn TrackLocal>;
        let sender = map_err(
            self.runtime
                .block_on(async move { pc.add_track(track_dyn).await }),
        )?;
        Ok(VideoTrackWriter::new(
            codec,
            track,
            sender,
            ssrc,
            self.runtime.clone(),
        ))
    }

    pub fn create_offer(&self) -> Result<String> {
        let pc = self.pc.clone();
        let offer = map_err(
            self.runtime
                .block_on(async move { pc.create_offer(None).await }),
        )?;
        Ok(offer.sdp)
    }

    pub fn create_answer(&self) -> Result<String> {
        let pc = self.pc.clone();
        let answer = map_err(
            self.runtime
                .block_on(async move { pc.create_answer(None).await }),
        )?;
        Ok(answer.sdp)
    }

    pub fn set_local_description(&self, sdp: &str, is_offer: bool) -> Result<()> {
        let desc = if is_offer {
            RTCSessionDescription::offer(sdp.to_string())
        } else {
            RTCSessionDescription::answer(sdp.to_string())
        };
        let desc = map_err(desc)?;
        let pc = self.pc.clone();
        map_err(
            self.runtime
                .block_on(async move { pc.set_local_description(desc).await }),
        )
    }

    pub fn set_remote_description(&self, sdp: &str, is_offer: bool) -> Result<()> {
        let desc = if is_offer {
            RTCSessionDescription::offer(sdp.to_string())
        } else {
            RTCSessionDescription::answer(sdp.to_string())
        };
        let desc = map_err(desc)?;
        let pc = self.pc.clone();
        map_err(
            self.runtime
                .block_on(async move { pc.set_remote_description(desc).await }),
        )
    }

    /// 当前本地描述(含已收集 candidate,非 trickle
    /// 交换时等 gathering_complete 后取)。
    pub fn local_description(&self) -> Option<String> {
        let pc = self.pc.clone();
        self.runtime
            .block_on(async move { pc.local_description().await })
            .map(|d| d.sdp)
    }

    pub fn add_ice_candidate(&self, candidate: RTCIceCandidateInit) -> Result<()> {
        let pc = self.pc.clone();
        map_err(
            self.runtime
                .block_on(async move { pc.add_ice_candidate(candidate).await }),
        )
    }

    /// 按 llcore remote_webrtc 载体字段加对端 candidate
    /// (candidate/sdpMid/sdpMLineIndex 三元组,壳与信令
    /// 载体直接对接,不必依赖 rtc 类型)。
    pub fn add_ice_candidate_parts(
        &self,
        candidate: &str,
        sdp_mid: Option<&str>,
        sdp_mline_index: Option<u16>,
    ) -> Result<()> {
        self.add_ice_candidate(RTCIceCandidateInit {
            candidate: candidate.to_string(),
            sdp_mid: sdp_mid.map(|m| m.to_string()),
            sdp_mline_index,
            ..Default::default()
        })
    }

    /// 取走已收集的本地 ICE candidate(trickle 信令用)。
    pub fn take_ice_candidates(&self) -> Vec<RTCIceCandidateInit> {
        std::mem::take(&mut *self.state.ice_candidates.lock().unwrap())
    }

    pub fn ice_gathering_complete(&self) -> bool {
        self.state.gathering_complete.load(Ordering::SeqCst)
    }

    pub fn connection_state(&self) -> String {
        self.state.connection_state.lock().unwrap().clone()
    }

    /// 取走对端创建的 DataChannel,包装成 llcore 同步
    /// 接缝(配置从通道属性回填)。
    pub fn take_data_channels(&self) -> Vec<WebRtcDataChannel> {
        let raw: Vec<Arc<dyn WrtcDataChannel>> =
            std::mem::take(&mut *self.state.data_channels.lock().unwrap());
        raw.into_iter()
            .map(|dc| {
                let query = dc.clone();
                let (label, ordered, max_retransmits, max_packet_life_time_ms) =
                    self.runtime.block_on(async move {
                        (
                            query.label().await.unwrap_or_default(),
                            query.ordered().await.unwrap_or(true),
                            query.max_retransmits().await.ok().flatten(),
                            query.max_packet_life_time().await.ok().flatten(),
                        )
                    });
                WebRtcDataChannel::wrap(
                    DataChannelConfig {
                        label,
                        ordered,
                        max_retransmits,
                        max_packet_life_time_ms,
                    },
                    dc,
                    self.runtime.clone(),
                )
            })
            .collect()
    }

    /// 取走对端视频轨(接收接缝)。
    pub fn take_remote_tracks(&self) -> Vec<RemoteVideoTrack> {
        let raw: Vec<Arc<dyn TrackRemote>> =
            std::mem::take(&mut *self.state.remote_tracks.lock().unwrap());
        raw.into_iter()
            .map(|t| RemoteVideoTrack::wrap(t, &self.runtime))
            .collect()
    }

    pub fn close(&self) {
        let pc = self.pc.clone();
        let _ = self.runtime.block_on(async move { pc.close().await });
    }
}
