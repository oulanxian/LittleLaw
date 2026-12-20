//! 体积探针:引用 LlPeer/DataChannel/视频轨/协商入口,
//! 测 release+strip 后 llwebrtc 链接进二进制的增量体积。
use llcore::remote_media::VideoCodec;
use llcore::remote_pipeline::DataChannelConfig;
use llwebrtc::{capability, LlPeer, LlPeerConfig, WebRtcRuntime};

fn main() {
    println!(
        "llwebrtc webrtc-rs {} transport codecs: {:?}",
        llwebrtc::WEBRTC_RS_VERSION,
        capability::transport_codecs()
    );
    let runtime = WebRtcRuntime::new().unwrap();
    let peer = LlPeer::new(runtime, LlPeerConfig::default()).unwrap();
    let _dc = peer
        .create_data_channel(DataChannelConfig::input_reliable())
        .unwrap();
    let _writer = peer.add_video_track(VideoCodec::Vp8).unwrap();
    println!("peer built");
}
