//! 编解码能力填充:webrtc-rs 实际支持集 ∩ 平台编解码能力。
//!
//! 诚实边界:webrtc-rs/rtc 只做 RTP 打包/解包与 SDP 协商,
//! **不含任何编解码器**。`register_default_codecs()` 注册的
//! 视频 mime 集(VP8/VP9/H264/AV1/HEVC,rtc 0.21.4
//! media_engine.rs 实查)决定"传输能承载什么";能不能编码/
//! 解码仍由平台硬编/软编决定,经 [`CodecSupport`] 传入
//! (软 VP8/VP9 由 [`crate::vpx`] 的 libvpx 提供,经
//! [`with_vpx_soft`] 并入)。本模块把两者求交后喂给
//! llcore 的 [`negotiate_codec`]/[`encoder_chain`],避免
//! 协商出传输层根本发不出去的 codec。

use llcore::remote_media::{
    encoder_chain, negotiate_codec, CodecSupport, NegotiatedCodec, VideoCodec,
};

/// webrtc-rs 0.21 `MediaEngine::register_default_codecs()`
/// 注册的视频 codec 集(传输可承载集)。
///
/// 注意 HEVC 在注册集内,但 llcore 策略
/// `VideoCodec::H265.webrtc_ok() == false`(主流实现支持
/// 碎片化),[`negotiate`] 仍不会选它;此处如实列出传输
/// 能力,策略过滤在 negotiate_codec 里。
pub fn transport_codecs() -> &'static [VideoCodec] {
    &[
        VideoCodec::Vp8,
        VideoCodec::Vp9,
        VideoCodec::H264,
        VideoCodec::Av1,
        VideoCodec::H265,
    ]
}

/// VideoCodec → SDP mime(与 rtc media_engine 常量一致)。
pub fn mime_type(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::Vp8 => "video/VP8",
        VideoCodec::Vp9 => "video/VP9",
        VideoCodec::Av1 => "video/AV1",
        VideoCodec::H264 => "video/H264",
        VideoCodec::H265 => "video/H265",
    }
}

/// 把平台能力与传输支持集求交:传输不支持的 codec 直接
/// 剔除;平台未声明的 codec 不补(webrtc-rs 本身不能编解码,
/// 不能凭传输支持就声称可编码)。结果按 transport_codecs
/// 顺序输出,便于日志/上报。
pub fn intersect_capabilities(
    platform: &[(VideoCodec, CodecSupport)],
) -> Vec<(VideoCodec, CodecSupport)> {
    transport_codecs()
        .iter()
        .filter_map(|codec| {
            platform
                .iter()
                .find(|(c, _)| c == codec)
                .map(|(_, support)| (*codec, *support))
        })
        .collect()
}

/// 把 libvpx 软 VP8/VP9 能力并入平台能力表:库在则
/// encode_sw/decode_sw 置 true(保留平台声明的硬编/
/// 硬解),`sw_encode_perf_ok` 取调用方
/// `vpx::measure_sw_perf` 实测结论——未测传 false,
/// 软档不入回退链。libvpx 缺失时原样返回平台表。
pub fn with_vpx_soft(
    platform: &[(VideoCodec, CodecSupport)],
    vp9_perf_ok: bool,
    vp8_perf_ok: bool,
) -> Vec<(VideoCodec, CodecSupport)> {
    let mut out: Vec<(VideoCodec, CodecSupport)> = platform.to_vec();
    for (codec, _) in crate::vpx::capabilities() {
        let perf_ok = match codec {
            VideoCodec::Vp9 => vp9_perf_ok,
            _ => vp8_perf_ok,
        };
        match out.iter_mut().find(|(c, _)| *c == codec) {
            Some((_, support)) => {
                support.encode_sw = true;
                support.decode_sw = true;
                support.sw_encode_perf_ok = perf_ok;
            }
            None => out.push((
                codec,
                CodecSupport {
                    encode_hw: false,
                    encode_sw: true,
                    decode_hw: false,
                    decode_sw: true,
                    sw_encode_perf_ok: perf_ok,
                },
            )),
        }
    }
    out
}

/// 协商:host/controller 平台能力先与传输集求交,再走
/// llcore 偏好序。`allow_non_webrtc` 固定 false(本 crate
/// 就是 WebRTC 传输,H265 策略排除)。
pub fn negotiate(
    host_platform: &[(VideoCodec, CodecSupport)],
    controller_platform: &[(VideoCodec, CodecSupport)],
    preferred: Option<VideoCodec>,
) -> Option<NegotiatedCodec> {
    negotiate_codec(
        &intersect_capabilities(host_platform),
        &intersect_capabilities(controller_platform),
        preferred,
        false,
    )
}

/// 回退链版协商(硬编失败 → 软 VP9 → 软 VP8…),
/// 供 remote_pipeline::FallbackEncoder 使用。
pub fn negotiate_chain(
    host_platform: &[(VideoCodec, CodecSupport)],
    controller_platform: &[(VideoCodec, CodecSupport)],
    preferred: Option<VideoCodec>,
) -> Vec<NegotiatedCodec> {
    encoder_chain(
        &intersect_capabilities(host_platform),
        &intersect_capabilities(controller_platform),
        preferred,
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sup(ehw: bool, esw: bool, dhw: bool, dsw: bool, perf: bool) -> CodecSupport {
        CodecSupport {
            encode_hw: ehw,
            encode_sw: esw,
            decode_hw: dhw,
            decode_sw: dsw,
            sw_encode_perf_ok: perf,
        }
    }

    #[test]
    fn intersect_drops_undeclared_and_keeps_transport_order() {
        // 平台只声明 VP8 软编;传输虽支持 H264,也不能凭空
        // 声称可编码。
        let platform = [(VideoCodec::Vp8, sup(false, true, false, true, true))];
        let got = intersect_capabilities(&platform);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, VideoCodec::Vp8);
    }

    #[test]
    fn negotiate_hw_h264_then_sw_fallback_chain() {
        let host = [
            (VideoCodec::H264, sup(true, false, false, false, false)),
            (VideoCodec::Vp9, sup(false, true, false, false, true)),
            (VideoCodec::Vp8, sup(false, true, false, false, true)),
            // H265 硬编虽有,策略排除。
            (VideoCodec::H265, sup(true, false, false, false, false)),
        ];
        let ctrl = [
            (VideoCodec::H264, sup(false, false, true, true, false)),
            (VideoCodec::Vp9, sup(false, false, false, true, false)),
            (VideoCodec::Vp8, sup(false, false, false, true, false)),
            (VideoCodec::H265, sup(false, false, true, false, false)),
        ];
        let n = negotiate(&host, &ctrl, None).unwrap();
        assert_eq!((n.codec, n.encode_hw), (VideoCodec::H264, true));
        let chain = negotiate_chain(&host, &ctrl, None);
        let got: Vec<(VideoCodec, bool)> = chain.iter().map(|x| (x.codec, x.encode_hw)).collect();
        assert_eq!(
            got,
            vec![
                (VideoCodec::H264, true),
                (VideoCodec::Vp9, false),
                (VideoCodec::Vp8, false),
            ]
        );
    }
}
