//! libvpx 软编/软解实测:合成桌面帧 → VP8/VP9 编码 →
//! 解码 → 像素 MAD 校验,报编码耗时/帧率/实际码率。
//!
//! 用法:cargo run --release -p llwebrtc --example vpx_bench
//! 无 libvpx 时打印不可用并退出(不假装有数据)。

use std::time::Instant;

use llcore::remote_media::{QosPolicy, VideoCodec, VideoQos};
use llcore::remote_pipeline::VideoEncoder;
use llwebrtc::vpx::{measure_sw_perf, probe, synthetic_desktop_frame, VpxDecoder, VpxEncoder};

fn mad(a: &[u8], b: &[u8]) -> f64 {
    let n = a.len().min(b.len());
    let sum: u64 = (0..n)
        .map(|i| (a[i] as i32 - b[i] as i32).unsigned_abs() as u64)
        .sum();
    sum as f64 / n.max(1) as f64
}

fn main() {
    let Some(info) = probe() else {
        println!("libvpx unavailable: no soft VP8/VP9 on this machine");
        return;
    };
    println!("libvpx {} ({:#x})", info.version_str, info.version);
    println!(
        "{:<5} {:>10} {:>6} {:>10} {:>10} {:>10} {:>9} {:>7}",
        "codec", "size", "fps", "enc ms/f", "dec ms/f", "kbps", "MAD", "perf30"
    );
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
        for (w, h) in [(640u32, 480u32), (1280, 720), (1920, 1080)] {
            let fps = 30u32;
            let frames = 90u64;
            let policy = QosPolicy {
                bitrate_bps: VideoQos::ceiling_bps(codec, w, h, fps) / 2,
                fps,
                scale_divisor: 1,
                force_keyframe: false,
            };
            let mut enc = VpxEncoder::new(codec).unwrap();
            let mut dec = VpxDecoder::new(codec).unwrap();
            let mut total_bytes = 0usize;
            let mut enc_ms = 0f64;
            let mut dec_ms = 0f64;
            let mut mad_sum = 0f64;
            let mut decoded = 0usize;
            for seq in 1..=frames {
                let frame = synthetic_desktop_frame(w, h, seq);
                let t = Instant::now();
                let encoded = enc.encode(&frame, &policy, seq == 1).unwrap().unwrap();
                enc_ms += t.elapsed().as_secs_f64() * 1000.0;
                total_bytes += encoded.payload.len();
                let t = Instant::now();
                let out = dec.decode(&encoded.payload).unwrap();
                dec_ms += t.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(out.len(), 1);
                assert_eq!((out[0].width, out[0].height), (w, h));
                mad_sum += mad(&out[0].to_bgra(), &frame.data);
                decoded += 1;
            }
            let perf = measure_sw_perf(codec, w, h, fps, 16).unwrap();
            println!(
                "{:<5} {:>10} {:>6} {:>10.2} {:>10.2} {:>10.0} {:>9.2} {:>7}",
                codec.as_str(),
                format!("{w}x{h}"),
                fps,
                enc_ms / frames as f64,
                dec_ms / frames as f64,
                total_bytes as f64 * 8.0 * fps as f64 / frames as f64 / 1000.0,
                mad_sum / decoded as f64,
                match perf.verdict() {
                    Some(true) => "pass",
                    Some(false) => "FAIL",
                    None => "n/a",
                }
            );
        }
    }
}
