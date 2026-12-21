//! remote_pipeline 远控媒体管线 + DataChannel 键鼠通道骨架(sans-IO)。
//!
//! 把已有零件接成一条可测的端到端链路:
//!
//! ```text
//! 被控: FrameSource(采集) → negotiate_codec(remote_media 协商)
//!       → VideoQos(码率/帧率/缩放建议) → VideoEncoder(平台硬编)
//!       → 媒体信封封装(本模块线格式) → 分片(webrtc_bridge LLF1)
//!       → DataChannel::send(背压门控:高水位丢非关键帧)
//! 主控: DataChannel::try_recv → Reassembler 重组 → 信封解码
//!       → 授权/序号/codec 校验 → FrameSink(平台解码/渲染)
//!       → QoS 反馈 / 关键帧请求(同通道反向)
//! 主控: RemoteController::send_input(授权/节流) → RemoteMessage 编码
//!       → DataChannel(可靠类/指针类分通道)
//! 被控: 解码 → RemoteHost::on_message(授权/能力/权限/序号门控)
//!       → HostEvent::Input → InputInjector(平台注入)
//! ```
//!
//! # 诚实标注:真 WebRTC 媒体在 llwebrtc crate
//!
//! 本模块(及整个 llcore)**没有 libwebrtc**,不链接任何
//! PeerConnection 实现。真 WebRTC 接缝在独立可选 crate
//! `native/llwebrtc`(webrtc-rs):实现 [`DataChannel`]
//! trait + 视频轨 sample writer,loopback 联调可测;
//! 移动端仍由原生壳用平台 WebRTC 栈实现同一 trait
//! (`send`→`RTCDataChannel.send`,`buffered_amount`→
//! `bufferedAmount`,`try_recv`←`onmessage` 队列),本模块只提供
//! [`LoopbackDataChannel`] 供联调与测试。键鼠走 DataChannel 是
//! 既定设计(见 remote.rs);**视频走 DataChannel 只是骨架/低帧率
//! 兜底路径**(截图式看屏、联调),生产媒体应走 WebRTC 视频轨
//! (RTP + GCC 拥塞控制),届时本模块的信封/分片层被平台 track
//! sender 替代,协商/QoS/授权门控逻辑保留。llcore 内置编码器只有
//! [`PassthroughEncoder`](原始帧直通,仅联调);真软 VP8/VP9
//! 编解码在 `native/llwebrtc` 的 vpx 模块(libvpx dlopen,
//! 注入 [`FallbackEncoder`] 软档,loopback 实测见其
//! tests/vpx_loopback.rs),C++ 桌面管线有同口径
//! `llremote::make_vpx_encoder`。硬编
//! (VideoToolbox/MediaFoundation/VAAPI/NVENC/MediaCodec)未接,
//! 原始帧载荷必须显式 `allow_raw_fallback` 才放行,不冒充协商
//! 出的 codec 码流。C++ 侧镜像实现见
//! `native/remote-desktop/include/llremote/data_channel.h`
//! (同一线格式;X11 XTest 真注入在那边,经 SessionController 门控)。
//!
//! # 授权门控
//!
//! 媒体发送/接收与键鼠注入都以 remote.rs 的会话授权为前提:
//! [`MediaSender`]/[`MediaReceiver`] 未 [`authorize`] 或信封
//! `session_id` 与已授权会话不一致一律丢弃并计数;键鼠发送经
//! [`RemoteController::send_input`](未 Active 直接报错、零字节
//! 上线),接收经 [`RemoteHost::on_message`](未授权/能力/权限/
//! 序号不符丢弃),注入器只见门控通过的事件。`authorize` 传入的
//! [`SessionInfo`] 应取自状态机的 `session_info()`,会话结束时
//! 调用方必须 `revoke()`(与一键断开同路径)。
//!
//! [`authorize`]: MediaSender::authorize

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::error::{Error, Result};
use crate::remote::{
    Capability, HostEvent, InputEvent, RemoteController, RemoteHost, RemoteMessage, SessionInfo,
};
use crate::remote_media::{
    EncoderFallback, NegotiatedCodec, QosPolicy, QosSample, VideoCodec, VideoQos,
};
use crate::webrtc_bridge::{fragment_envelope, Reassembler, MAX_FRAME_BYTES};

/// 媒体通道标签(骨架/兜底;生产视频走 RTP 轨时不用)。
pub const MEDIA_CHANNEL_LABEL: &str = "littlelaw-remote-media";
/// 键鼠可靠类通道标签(按键/按钮/文本/剪贴板/拖拽标记,有序可靠)。
pub const INPUT_RELIABLE_CHANNEL_LABEL: &str = "littlelaw-remote-input";
/// 指针类通道标签(移动/滚轮/标注,可丢过期包:不可靠、无序)。
pub const INPUT_POINTER_CHANNEL_LABEL: &str = "littlelaw-remote-pointer";

/// 媒体信封魔数。与分片魔数 `LLF1`、信令帧首字节均不同,
/// 同通道混流时可区分(正常部署三通道分开,不混流)。
pub const MEDIA_MAGIC: &[u8; 4] = b"LLRM";
/// 媒体信封线格式版本。
pub const MEDIA_WIRE_VERSION: u8 = 1;
/// 媒体信封头长:magic4+ver1+kind1+session8+seq8+ts8+display2+
/// w4+h4+codec1+flags1+payload_len4。
pub const MEDIA_HEADER_BYTES: usize = 46;
/// 单帧载荷上限(原始 4K BGRA 约 33MB 已超限:原始兜底只适合
/// 低分辨率/截图,生产硬编帧远小于此)。
pub const MAX_MEDIA_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

// ---------------------------------------------------------------------
// DataChannel 抽象(接缝:平台 WebRTC 实现 / loopback)
// ---------------------------------------------------------------------

/// DataChannel 配置(对应 RTCDataChannelInit)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataChannelConfig {
    pub label: String,
    pub ordered: bool,
    /// None = 可靠重传;Some(0) = 不重传。
    pub max_retransmits: Option<u16>,
    pub max_packet_life_time_ms: Option<u16>,
}

impl DataChannelConfig {
    /// 媒体骨架通道:有序可靠(分片重组依赖不丢片),
    /// 背压靠发送侧丢帧而非通道积压。
    pub fn media() -> Self {
        DataChannelConfig {
            label: MEDIA_CHANNEL_LABEL.into(),
            ordered: true,
            max_retransmits: None,
            max_packet_life_time_ms: None,
        }
    }
    /// 键鼠可靠类:有序可靠。
    pub fn input_reliable() -> Self {
        DataChannelConfig {
            label: INPUT_RELIABLE_CHANNEL_LABEL.into(),
            ordered: true,
            max_retransmits: None,
            max_packet_life_time_ms: None,
        }
    }
    /// 指针类:无序不重传,过期移动包丢了就丢了
    /// (被控侧另有序号水位丢弃迟到包)。
    pub fn input_pointer() -> Self {
        DataChannelConfig {
            label: INPUT_POINTER_CHANNEL_LABEL.into(),
            ordered: false,
            max_retransmits: Some(0),
            max_packet_life_time_ms: None,
        }
    }
}

/// DataChannel 发送/接收抽象。**这是与真 WebRTC 的接缝**:
/// 平台壳用 libwebrtc/浏览器 RTCDataChannel 实现本 trait,
/// 内核不持有 PeerConnection。`send` 的入参是已分片的单帧
/// (≤[`MAX_FRAME_BYTES`]);`buffered_amount` 对应
/// `RTCDataChannel.bufferedAmount`,是背压判定的输入。
pub trait DataChannel {
    fn config(&self) -> &DataChannelConfig;
    fn is_open(&self) -> bool;
    /// 已排队未发出的字节数(SCTP 发送缓冲)。
    fn buffered_amount(&self) -> usize;
    /// 发送一帧。通道关闭/缓冲满返回 Err,调用方按丢帧处理
    /// (媒体)或报错上抛(键鼠可靠类)。
    fn send(&mut self, frame: &[u8]) -> Result<()>;
    /// 取一条对端发来的消息(onmessage 队列),无则 None。
    fn try_recv(&mut self) -> Option<Vec<u8>>;
}

type SharedQueue = Arc<Mutex<VecDeque<Vec<u8>>>>;

fn queue_bytes(q: &SharedQueue) -> usize {
    q.lock().unwrap().iter().map(|m| m.len()).sum()
}

/// Loopback DataChannel:一对互连的内存队列,模拟 SCTP 缓冲
/// (`buffered_amount` = 对端未消费的排队字节)。仅供联调/测试,
/// 不是生产传输。`capacity_bytes` 模拟发送缓冲上限,超限
/// `send` 报错(真通道表现为 bufferedAmount 持续增长或抛错,
/// 平台实现二选一,上层背压逻辑两种都覆盖)。
pub struct LoopbackDataChannel {
    config: DataChannelConfig,
    inbox: SharedQueue,
    outbox: SharedQueue,
    open: bool,
    capacity_bytes: Option<usize>,
}

impl LoopbackDataChannel {
    /// 建一对互连通道(两端配置相同,模拟同一条 DC 的两端)。
    pub fn pair(config: DataChannelConfig) -> (Self, Self) {
        Self::pair_with_capacity(config, None)
    }

    pub fn pair_with_capacity(
        config: DataChannelConfig,
        capacity_bytes: Option<usize>,
    ) -> (Self, Self) {
        let a_to_b: SharedQueue = Arc::new(Mutex::new(VecDeque::new()));
        let b_to_a: SharedQueue = Arc::new(Mutex::new(VecDeque::new()));
        (
            LoopbackDataChannel {
                config: config.clone(),
                inbox: b_to_a.clone(),
                outbox: a_to_b.clone(),
                open: true,
                capacity_bytes,
            },
            LoopbackDataChannel {
                config,
                inbox: a_to_b,
                outbox: b_to_a,
                open: true,
                capacity_bytes,
            },
        )
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }
    pub fn set_capacity_bytes(&mut self, capacity: Option<usize>) {
        self.capacity_bytes = capacity;
    }
    /// 本端收件箱排队消息数(测试断言用)。
    pub fn queued_messages(&self) -> usize {
        self.inbox.lock().unwrap().len()
    }
}

impl DataChannel for LoopbackDataChannel {
    fn config(&self) -> &DataChannelConfig {
        &self.config
    }
    fn is_open(&self) -> bool {
        self.open
    }
    fn buffered_amount(&self) -> usize {
        queue_bytes(&self.outbox)
    }
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        if !self.open {
            return Err(Error::Io("data channel closed".into()));
        }
        if frame.len() > MAX_FRAME_BYTES {
            return Err(Error::Arg("frame exceeds data channel limit"));
        }
        if let Some(cap) = self.capacity_bytes {
            if self.buffered_amount() + frame.len() > cap {
                return Err(Error::Io("data channel buffer full".into()));
            }
        }
        self.outbox.lock().unwrap().push_back(frame.to_vec());
        Ok(())
    }
    fn try_recv(&mut self) -> Option<Vec<u8>> {
        self.inbox.lock().unwrap().pop_front()
    }
}

// ---------------------------------------------------------------------
// 采集帧 / 编码帧
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8888,
    Rgba8888,
    /// Y 平面后接交织 UV,stride 为 Y 行字节数。
    Nv12,
}

impl PixelFormat {
    fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Nv12 => 1,
            _ => 4,
        }
    }
}

/// 一帧采集画面(平台截屏产出;骨架里数据进内核仅供联调,
/// 生产路径帧留在平台层直送硬编,见模块头诚实标注)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedFrame {
    pub display_id: u16,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub timestamp_ms: i64,
    pub sequence: u64,
    /// 画面变化比例千分比(脏区/全屏),喂 QoS 静态判定。
    pub changed_permille: u32,
    pub data: Vec<u8>,
}

impl CapturedFrame {
    pub fn validate(&self) -> Result<()> {
        if self.width == 0 || self.width > 65_535 || self.height == 0 || self.height > 65_535 {
            return Err(Error::Arg("invalid frame dimensions"));
        }
        let row = self.width as usize * self.format.bytes_per_pixel();
        if (self.stride as usize) < row {
            return Err(Error::Arg("frame stride too small"));
        }
        let min_len = self.stride as usize * (self.height as usize - 1) + row;
        if self.data.len() < min_len {
            return Err(Error::Arg("frame data truncated"));
        }
        if self.changed_permille > 1000 {
            return Err(Error::Arg("changed_permille out of range"));
        }
        Ok(())
    }
}

/// 截屏帧源抽象(平台实现:XShm/DXGI/ScreenCaptureKit/portal,
/// C++ 侧 llremote::FrameSource 是同一形状)。
pub trait FrameSource {
    fn next_frame(&mut self) -> Result<Option<CapturedFrame>>;
    fn name(&self) -> &'static str;
}

/// 合成帧源(loopback/测试):序号相关渐变图案,无真实截屏。
pub struct SyntheticFrameSource {
    pub display_id: u16,
    pub width: u32,
    pub height: u32,
    seq: u64,
    remaining: Option<u64>,
}

impl SyntheticFrameSource {
    pub fn new(width: u32, height: u32) -> Self {
        SyntheticFrameSource {
            display_id: 0,
            width,
            height,
            seq: 0,
            remaining: None,
        }
    }
    pub fn with_frame_count(mut self, count: u64) -> Self {
        self.remaining = Some(count);
        self
    }
}

impl FrameSource for SyntheticFrameSource {
    fn next_frame(&mut self) -> Result<Option<CapturedFrame>> {
        if let Some(r) = self.remaining {
            if r == 0 {
                return Ok(None);
            }
            self.remaining = Some(r - 1);
        }
        self.seq += 1;
        let stride = self.width * 4;
        let mut data = vec![0u8; (stride * self.height) as usize];
        for (i, b) in data.iter_mut().enumerate() {
            *b = ((i as u64 + self.seq * 31) & 0xff) as u8;
        }
        Ok(Some(CapturedFrame {
            display_id: self.display_id,
            width: self.width,
            height: self.height,
            stride,
            format: PixelFormat::Bgra8888,
            timestamp_ms: self.seq as i64 * 33,
            sequence: self.seq,
            changed_permille: 500,
            data,
        }))
    }
    fn name(&self) -> &'static str {
        "synthetic"
    }
}

/// 编码载荷种类。原始帧与协商 codec 码流严格区分:
/// 原始帧不冒充 H264 等码流,放行需显式开关。
/// Jpeg/Png 为静图帧(每帧独立完整图片,无帧间依赖):
/// 壳截屏直编 JPEG 是无硬编/无 DataChannel 时的画面
/// 通道,经信令逐分片投递亦可承载;不进 VideoCodec
/// 协商集(WebRTC RTP 轨不承载,llwebrtc 穷举匹配
/// 不受影响),由 mediaConfigure 显式选定后收发端
/// 按 still_image 门控放行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadKind {
    RawBgra,
    Bitstream(VideoCodec),
    Jpeg,
    Png,
}

impl PayloadKind {
    /// 线格式 codec 字节:与 remote_media::VideoCodec 判别值一致,
    /// 原始帧 255。C++ 侧 codec_wire_byte 同映射。
    pub fn wire_byte(self) -> u8 {
        match self {
            PayloadKind::RawBgra => 255,
            PayloadKind::Bitstream(c) => c as u8,
            // 5/6 为新增值,旧值 0..=4/255 不变(wire 兼容:
            // 旧端收到 5/6 报 unknown codec byte 丢帧,
            // 不会误解为其它 codec)。
            PayloadKind::Jpeg => 5,
            PayloadKind::Png => 6,
        }
    }
    /// 静图帧:每帧自包含,恒按关键帧处理(不等待关键
    /// 帧、不受 fps 门控丢弃,见 MediaSender::send_encoded)。
    pub fn is_still_image(self) -> bool {
        matches!(self, PayloadKind::Jpeg | PayloadKind::Png)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            PayloadKind::RawBgra => "raw",
            PayloadKind::Bitstream(c) => c.as_str(),
            PayloadKind::Jpeg => "jpeg",
            PayloadKind::Png => "png",
        }
    }
    pub fn from_wire_byte(v: u8) -> Result<Self> {
        Ok(match v {
            0 => PayloadKind::Bitstream(VideoCodec::Vp8),
            1 => PayloadKind::Bitstream(VideoCodec::Vp9),
            2 => PayloadKind::Bitstream(VideoCodec::Av1),
            3 => PayloadKind::Bitstream(VideoCodec::H264),
            4 => PayloadKind::Bitstream(VideoCodec::H265),
            5 => PayloadKind::Jpeg,
            6 => PayloadKind::Png,
            255 => PayloadKind::RawBgra,
            _ => return Err(Error::Format("unknown media codec byte")),
        })
    }
}

/// 编码后一帧(平台硬编产出;骨架里只有原始直通)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    pub payload_kind: PayloadKind,
    pub keyframe: bool,
    pub display_id: u16,
    pub width: u32,
    pub height: u32,
    pub timestamp_ms: i64,
    pub sequence: u64,
    pub payload: Vec<u8>,
}

/// 视频编码器抽象(平台硬编实现;QoS 策略经 encode 入参与
/// set_bitrate_bps/set_fps 下发,不支持在线改的返回 false,
/// 调用方决定是否重开编码器——重开必须强制关键帧)。
pub trait VideoEncoder {
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        policy: &QosPolicy,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>>;
    fn set_bitrate_bps(&mut self, _bps: u32) -> bool {
        false
    }
    fn set_fps(&mut self, _fps: u32) -> bool {
        false
    }
    fn name(&self) -> &'static str;
    /// 本编码器产出的 codec(原始直通为 None)。回退链按
    /// (codec, 硬/软)匹配编码器实例,平台实现应如实声明;
    /// 声明与实际产出不符时 FallbackEncoder 会拒帧。
    fn codec(&self) -> Option<VideoCodec> {
        None
    }
    /// 是否硬件编码(VRAM 纹理直编亦属此类)。
    fn is_hardware(&self) -> bool {
        false
    }
}

/// 硬编兜底软编的组合编码器:按
/// [`crate::remote_media::encoder_chain`] 顺序持有各档平台
/// 编码器,当前档报错即按 [`EncoderFallback`] 规则降级
/// (硬编失败直达软 VP9,其后软 VP8…)并以强制关键帧重试
/// 本帧;链尽把错误上抛(调用方降级截图模式并明示)。
///
/// 诚实标注:本组合器不含任何真实编解码。纯 Rust 无成熟
/// VP8/VP9 编码器(见 remote_media 回退节平台表),各档
/// 编码器须平台层实现本 trait 后注入:硬编
/// (VideoToolbox/MediaFoundation/VAAPI/NVENC/MediaCodec)、
/// 软编(libvpx 打包或 Android c2.android.vp8/vp9)。
/// 未注入的档位在降级时跳过,不假装可用。
pub struct FallbackEncoder {
    fallback: EncoderFallback,
    encoders: Vec<(NegotiatedCodec, Box<dyn VideoEncoder>)>,
    /// 最近一次切换后的新档位(供调用方重协商/通知对端,
    /// 取走后清空)。
    pending_switch: Option<NegotiatedCodec>,
}

impl FallbackEncoder {
    /// `encoders` 为 (档位, 实例);档位应来自 encoder_chain。
    /// 链首无对应实例时构造即降级到第一个有实例的档位;
    /// 全无实例返回 Err。
    pub fn new(
        chain: Vec<NegotiatedCodec>,
        encoders: Vec<(NegotiatedCodec, Box<dyn VideoEncoder>)>,
    ) -> Result<Self> {
        let fallback = EncoderFallback::new(chain).ok_or(Error::Arg("empty encoder chain"))?;
        let mut me = FallbackEncoder {
            fallback,
            encoders,
            pending_switch: None,
        };
        // 链首无实例:逐级降到有实例的档位(硬档无实例时
        // advance 会跳软档,与硬编不可用语义一致)。
        while me.current_encoder_index().is_none() {
            if me.fallback.on_encode_error().is_none() {
                return Err(Error::Arg("no encoder instance for chain"));
            }
        }
        Ok(me)
    }

    fn current_encoder_index(&self) -> Option<usize> {
        let cur = self.fallback.current();
        self.encoders.iter().position(|(n, e)| {
            n.codec == cur.codec
                && n.encode_hw == cur.encode_hw
                && e.codec() == Some(cur.codec)
                && e.is_hardware() == cur.encode_hw
        })
    }

    pub fn current(&self) -> NegotiatedCodec {
        self.fallback.current()
    }
    pub fn switches(&self) -> u32 {
        self.fallback.switches()
    }
    /// 取走待通知的档位切换(重协商 codec 后调用)。
    pub fn take_pending_switch(&mut self) -> Option<NegotiatedCodec> {
        self.pending_switch.take()
    }
    /// 喂编码耗时做性能降级判定;降级发生返回新档位,
    /// 下一帧起用新编码器且强制关键帧。
    pub fn on_encode_sample(&mut self, encode_ms: u32, target_fps: u32) -> Option<NegotiatedCodec> {
        let next = self.fallback.on_encode_sample(encode_ms, target_fps)?;
        // 新档无实例则继续降,链尽保持原档返回 None。
        let mut cur = next;
        while self.current_encoder_index().is_none() {
            cur = self.fallback.on_encode_error()?;
        }
        self.pending_switch = Some(cur);
        Some(cur)
    }
}

impl VideoEncoder for FallbackEncoder {
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        policy: &QosPolicy,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        let mut force = force_keyframe || self.pending_switch.is_some();
        loop {
            let idx = self
                .current_encoder_index()
                .ok_or(Error::Io("no encoder instance for current tier".into()))?;
            match self.encoders[idx].1.encode(frame, policy, force) {
                Ok(Some(encoded)) => {
                    // 产出 codec 必须与当前档一致,不冒充。
                    if encoded.payload_kind != PayloadKind::Bitstream(self.fallback.current().codec)
                    {
                        return Err(Error::Format("encoder output codec mismatch"));
                    }
                    return Ok(Some(encoded));
                }
                Ok(None) => return Ok(None), // 编码器缓冲中,非失败
                Err(e) => {
                    // 降级重试本帧;新档无实例继续降;链尽上抛。
                    let mut next = self.fallback.on_encode_error();
                    while next.is_some() && self.current_encoder_index().is_none() {
                        next = self.fallback.on_encode_error();
                    }
                    match next {
                        Some(n) => {
                            self.pending_switch = Some(n);
                            force = true;
                        }
                        None => return Err(e),
                    }
                }
            }
        }
    }
    fn set_bitrate_bps(&mut self, bps: u32) -> bool {
        match self.current_encoder_index() {
            Some(idx) => self.encoders[idx].1.set_bitrate_bps(bps),
            None => false,
        }
    }
    fn set_fps(&mut self, fps: u32) -> bool {
        match self.current_encoder_index() {
            Some(idx) => self.encoders[idx].1.set_fps(fps),
            None => false,
        }
    }
    fn name(&self) -> &'static str {
        "fallback-chain"
    }
    fn codec(&self) -> Option<VideoCodec> {
        Some(self.fallback.current().codec)
    }
    fn is_hardware(&self) -> bool {
        self.fallback.current().encode_hw
    }
}

/// 原始帧直通"编码器":仅联调/截图兜底,不是生产编码路径。
/// 每帧独立,恒为关键帧。
#[derive(Debug, Default)]
pub struct PassthroughEncoder;

impl VideoEncoder for PassthroughEncoder {
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        _policy: &QosPolicy,
        _force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        frame.validate()?;
        Ok(Some(EncodedFrame {
            payload_kind: PayloadKind::RawBgra,
            keyframe: true,
            display_id: frame.display_id,
            width: frame.width,
            height: frame.height,
            timestamp_ms: frame.timestamp_ms,
            sequence: frame.sequence,
            payload: frame.data.clone(),
        }))
    }
    fn name(&self) -> &'static str {
        "raw-passthrough"
    }
}

/// 对端收到的完整帧(已过授权/序号/codec 校验)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedFrame {
    pub session_id: u64,
    pub payload_kind: PayloadKind,
    pub keyframe: bool,
    pub display_id: u16,
    pub width: u32,
    pub height: u32,
    pub timestamp_ms: i64,
    pub sequence: u64,
    pub payload: Vec<u8>,
}

/// 帧出口抽象(平台解码器/渲染;骨架提供记录与日志实现)。
pub trait FrameSink {
    fn on_frame(&mut self, frame: &ReceivedFrame) -> Result<()>;
}

/// 记录型帧出口(loopback 断言用)。
#[derive(Debug, Default)]
pub struct RecordingFrameSink {
    pub frames: Vec<ReceivedFrame>,
}

impl FrameSink for RecordingFrameSink {
    fn on_frame(&mut self, frame: &ReceivedFrame) -> Result<()> {
        self.frames.push(frame.clone());
        Ok(())
    }
}

/// 日志型帧出口:只记元数据,不留像素。
#[derive(Debug, Default)]
pub struct LogFrameSink {
    pub lines: Vec<String>,
}

impl FrameSink for LogFrameSink {
    fn on_frame(&mut self, frame: &ReceivedFrame) -> Result<()> {
        self.lines.push(format!(
            "frame seq={} {}x{} codec={} key={} {}B",
            frame.sequence,
            frame.width,
            frame.height,
            frame.payload_kind.wire_byte(),
            frame.keyframe,
            frame.payload.len()
        ));
        Ok(())
    }
}

// ---------------------------------------------------------------------
// 媒体信封线格式
// ---------------------------------------------------------------------

/// 媒体通道消息:帧(被控→主控)、关键帧请求与 QoS 反馈
/// (主控→被控,同通道反向)。
#[derive(Debug, Clone, PartialEq)]
pub enum MediaMessage {
    Frame(ReceivedFrame),
    KeyframeRequest {
        session_id: u64,
        last_frame_seq: u64,
    },
    QosFeedback {
        session_id: u64,
        sample: QosSample,
    },
}

impl MediaMessage {
    pub fn session_id(&self) -> u64 {
        match self {
            MediaMessage::Frame(f) => f.session_id,
            MediaMessage::KeyframeRequest { session_id, .. } => *session_id,
            MediaMessage::QosFeedback { session_id, .. } => *session_id,
        }
    }
}

/// 编码媒体信封。非法字段报 Arg,不产出字节。
pub fn encode_media_message(msg: &MediaMessage) -> Result<Vec<u8>> {
    if msg.session_id() == 0 {
        return Err(Error::Arg("media session_id must be nonzero"));
    }
    let mut out = Vec::new();
    out.extend_from_slice(MEDIA_MAGIC);
    out.push(MEDIA_WIRE_VERSION);
    match msg {
        MediaMessage::Frame(f) => {
            if f.width == 0 || f.width > 65_535 || f.height == 0 || f.height > 65_535 {
                return Err(Error::Arg("invalid frame dimensions"));
            }
            if f.payload.len() > MAX_MEDIA_PAYLOAD_BYTES {
                return Err(Error::Arg("media payload too large"));
            }
            out.push(1);
            out.extend_from_slice(&f.session_id.to_le_bytes());
            out.extend_from_slice(&f.sequence.to_le_bytes());
            out.extend_from_slice(&f.timestamp_ms.to_le_bytes());
            out.extend_from_slice(&f.display_id.to_le_bytes());
            out.extend_from_slice(&f.width.to_le_bytes());
            out.extend_from_slice(&f.height.to_le_bytes());
            out.push(f.payload_kind.wire_byte());
            out.push(f.keyframe as u8);
            out.extend_from_slice(&(f.payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&f.payload);
        }
        MediaMessage::KeyframeRequest {
            session_id,
            last_frame_seq,
        } => {
            out.push(2);
            out.extend_from_slice(&session_id.to_le_bytes());
            out.extend_from_slice(&last_frame_seq.to_le_bytes());
        }
        MediaMessage::QosFeedback { session_id, sample } => {
            if sample.loss_permille > 1000 || sample.changed_permille > 1000 {
                return Err(Error::Arg("qos permille out of range"));
            }
            out.push(3);
            out.extend_from_slice(&session_id.to_le_bytes());
            for v in [
                sample.rtt_ms,
                sample.loss_permille,
                sample.encode_ms,
                sample.queued_frames,
                sample.changed_permille,
            ] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    Ok(out)
}

/// 解码媒体信封,严格校验:魔数/版本/种类/长度精确匹配,
/// 保留位为 0,字段区间合法,任一不符报 Format。
pub fn decode_media_message(bytes: &[u8]) -> Result<MediaMessage> {
    if bytes.len() < 14 || &bytes[0..4] != MEDIA_MAGIC {
        return Err(Error::Format("bad media envelope magic"));
    }
    if bytes[4] != MEDIA_WIRE_VERSION {
        return Err(Error::Format("unsupported media wire version"));
    }
    let kind = bytes[5];
    let session_id = u64::from_le_bytes(bytes[6..14].try_into().unwrap());
    if session_id == 0 {
        return Err(Error::Format("media session_id zero"));
    }
    match kind {
        1 => {
            if bytes.len() < MEDIA_HEADER_BYTES {
                return Err(Error::Format("media frame header truncated"));
            }
            let sequence = u64::from_le_bytes(bytes[14..22].try_into().unwrap());
            let timestamp_ms = i64::from_le_bytes(bytes[22..30].try_into().unwrap());
            let display_id = u16::from_le_bytes(bytes[30..32].try_into().unwrap());
            let width = u32::from_le_bytes(bytes[32..36].try_into().unwrap());
            let height = u32::from_le_bytes(bytes[36..40].try_into().unwrap());
            let payload_kind = PayloadKind::from_wire_byte(bytes[40])?;
            let flags = bytes[41];
            if flags & !1 != 0 {
                return Err(Error::Format("media frame reserved flags set"));
            }
            let payload_len = u32::from_le_bytes(bytes[42..46].try_into().unwrap()) as usize;
            if payload_len > MAX_MEDIA_PAYLOAD_BYTES {
                return Err(Error::Format("media payload too large"));
            }
            if bytes.len() != MEDIA_HEADER_BYTES + payload_len {
                return Err(Error::Format("media frame length mismatch"));
            }
            if width == 0 || width > 65_535 || height == 0 || height > 65_535 {
                return Err(Error::Format("invalid frame dimensions"));
            }
            Ok(MediaMessage::Frame(ReceivedFrame {
                session_id,
                payload_kind,
                keyframe: flags & 1 == 1,
                display_id,
                width,
                height,
                timestamp_ms,
                sequence,
                payload: bytes[MEDIA_HEADER_BYTES..].to_vec(),
            }))
        }
        2 => {
            if bytes.len() != 22 {
                return Err(Error::Format("keyframe request length mismatch"));
            }
            Ok(MediaMessage::KeyframeRequest {
                session_id,
                last_frame_seq: u64::from_le_bytes(bytes[14..22].try_into().unwrap()),
            })
        }
        3 => {
            if bytes.len() != 34 {
                return Err(Error::Format("qos feedback length mismatch"));
            }
            let mut v = [0u32; 5];
            for (i, slot) in v.iter_mut().enumerate() {
                let off = 14 + i * 4;
                *slot = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
            }
            if v[1] > 1000 || v[4] > 1000 {
                return Err(Error::Format("qos permille out of range"));
            }
            Ok(MediaMessage::QosFeedback {
                session_id,
                sample: QosSample {
                    rtt_ms: v[0],
                    loss_permille: v[1],
                    encode_ms: v[2],
                    queued_frames: v[3],
                    changed_permille: v[4],
                },
            })
        }
        _ => Err(Error::Format("unknown media message kind")),
    }
}

// ---------------------------------------------------------------------
// QoS 档位与丢帧判定(纯逻辑)
// ---------------------------------------------------------------------

/// 码率档位(UI 展示/预设映射用;实际控制量是 QosPolicy 数值)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitrateTier {
    /// 静态画面省电档。
    Static,
    Low,
    Medium,
    High,
    Ultra,
}

impl BitrateTier {
    pub fn as_str(self) -> &'static str {
        match self {
            BitrateTier::Static => "static",
            BitrateTier::Low => "low",
            BitrateTier::Medium => "medium",
            BitrateTier::High => "high",
            BitrateTier::Ultra => "ultra",
        }
    }
}

pub fn tier_for_policy(policy: &QosPolicy) -> BitrateTier {
    if policy.fps <= 5 && policy.bitrate_bps <= 400_000 {
        BitrateTier::Static
    } else if policy.bitrate_bps < 800_000 {
        BitrateTier::Low
    } else if policy.bitrate_bps < 2_500_000 {
        BitrateTier::Medium
    } else if policy.bitrate_bps < 6_000_000 {
        BitrateTier::High
    } else {
        BitrateTier::Ultra
    }
}

/// 背压水位:buffered_amount 达高水位丢非关键帧,
/// 达硬上限连关键帧也丢(宁可请求重发关键帧,不积压延迟)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackpressureConfig {
    pub high_water_bytes: usize,
    pub hard_cap_bytes: usize,
}

impl Default for BackpressureConfig {
    fn default() -> Self {
        BackpressureConfig {
            high_water_bytes: 512 * 1024,
            hard_cap_bytes: 2 * 1024 * 1024,
        }
    }
}

impl BackpressureConfig {
    pub fn validate(&self) -> Result<()> {
        if self.high_water_bytes == 0 || self.hard_cap_bytes <= self.high_water_bytes {
            return Err(Error::Arg("invalid backpressure watermarks"));
        }
        Ok(())
    }
}

/// 单帧发送判定(纯函数,便于穷举测试)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDecision {
    Send,
    /// 距上一帧未满帧间隔(QoS 帧率门控)。
    DropFpsGate,
    /// 通道积压超水位。
    DropBackpressure,
    /// 已丢帧等待关键帧,非关键帧不可解码,继续丢。
    DropWaitingKeyframe,
}

/// 丢帧判定:等待关键帧 > 背压 > 帧率门控。
/// 关键帧可越过高水位与帧率门控(恢复画面优先),
/// 但越不过硬上限。
pub fn decide_frame(
    policy: &QosPolicy,
    cfg: &BackpressureConfig,
    buffered_amount: usize,
    frame_bytes: usize,
    keyframe: bool,
    waiting_keyframe: bool,
    ms_since_last_sent: Option<i64>,
) -> FrameDecision {
    if waiting_keyframe && !keyframe {
        return FrameDecision::DropWaitingKeyframe;
    }
    if buffered_amount >= cfg.hard_cap_bytes {
        return FrameDecision::DropBackpressure;
    }
    if !keyframe
        && (buffered_amount >= cfg.high_water_bytes
            || buffered_amount.saturating_add(frame_bytes) > cfg.hard_cap_bytes)
    {
        return FrameDecision::DropBackpressure;
    }
    if !keyframe {
        if let Some(since) = ms_since_last_sent {
            let interval_ms = 1000 / policy.fps.max(1) as i64;
            if since < interval_ms {
                return FrameDecision::DropFpsGate;
            }
        }
    }
    FrameDecision::Send
}

// ---------------------------------------------------------------------
// 媒体发送端(被控)
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    Unauthorized,
    ChannelClosed,
    Backpressure,
    FpsGate,
    WaitingKeyframe,
    CodecMismatch,
    RawNotAllowed,
    TooLarge,
    StaleSeq,
    UnexpectedControl,
}

impl DropReason {
    pub fn as_str(self) -> &'static str {
        match self {
            DropReason::Unauthorized => "unauthorized",
            DropReason::ChannelClosed => "channel_closed",
            DropReason::Backpressure => "backpressure",
            DropReason::FpsGate => "fps_gate",
            DropReason::WaitingKeyframe => "waiting_keyframe",
            DropReason::CodecMismatch => "codec_mismatch",
            DropReason::RawNotAllowed => "raw_not_allowed",
            DropReason::TooLarge => "too_large",
            DropReason::StaleSeq => "stale_seq",
            DropReason::UnexpectedControl => "unexpected_control",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameSendOutcome {
    Sent { fragments: usize, bytes: usize },
    Dropped(DropReason),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaSenderStats {
    pub frames_sent: u64,
    pub bytes_sent: u64,
    pub fragments_sent: u64,
    pub dropped_unauthorized: u64,
    pub dropped_backpressure: u64,
    pub dropped_fps_gate: u64,
    pub dropped_waiting_keyframe: u64,
    pub dropped_codec: u64,
    pub feedback_applied: u64,
    pub keyframe_requests: u64,
}

/// 媒体发送端:协商结果 + QoS + 背压 + 授权门控。
/// `negotiated` 来自 [`crate::remote_media::negotiate_codec`];
/// 为 None 表示无共同 codec,码流帧一律丢弃(调用方应降级
/// 截图模式并明示),原始帧仅 `allow_raw_fallback` 时放行。
pub struct MediaSender {
    session: Option<SessionInfo>,
    negotiated: Option<NegotiatedCodec>,
    qos: VideoQos,
    policy: QosPolicy,
    backpressure: BackpressureConfig,
    allow_raw_fallback: bool,
    /// 显式选定的静图 codec(Jpeg/Png);None 时静图帧
    /// 按 codec_mismatch 丢弃,与码流帧同口径门控。
    still_image: Option<PayloadKind>,
    next_msg_id: u32,
    last_sent_ms: Option<i64>,
    waiting_keyframe: bool,
    pending_force_keyframe: bool,
    control_reassembler: Reassembler,
    stats: MediaSenderStats,
}

impl MediaSender {
    pub fn new(
        negotiated: Option<NegotiatedCodec>,
        width: u32,
        height: u32,
        max_fps: u32,
        backpressure: BackpressureConfig,
        allow_raw_fallback: bool,
    ) -> Result<Self> {
        backpressure.validate()?;
        if width == 0 || height == 0 {
            return Err(Error::Arg("invalid media dimensions"));
        }
        let codec = negotiated.map(|n| n.codec).unwrap_or(VideoCodec::Vp8);
        let qos = VideoQos::new(codec, width, height, max_fps);
        let policy = qos.policy();
        Ok(MediaSender {
            session: None,
            negotiated,
            qos,
            policy,
            backpressure,
            allow_raw_fallback,
            still_image: None,
            next_msg_id: 1,
            last_sent_ms: None,
            waiting_keyframe: true,
            pending_force_keyframe: true,
            control_reassembler: Reassembler::new(),
            stats: MediaSenderStats::default(),
        })
    }

    /// 绑定已授权会话(取自 RemoteHost::session_info())。
    /// 新会话首帧必须是关键帧。
    pub fn authorize(&mut self, session: SessionInfo) {
        self.session = Some(session);
        self.waiting_keyframe = true;
        self.pending_force_keyframe = true;
        self.last_sent_ms = None;
    }

    /// 会话结束/一键断开:立即停发,后续帧按未授权丢弃。
    pub fn revoke(&mut self) {
        self.session = None;
        self.waiting_keyframe = true;
        self.pending_force_keyframe = true;
    }

    pub fn is_authorized(&self) -> bool {
        self.session.is_some()
    }
    pub fn negotiated(&self) -> Option<NegotiatedCodec> {
        self.negotiated
    }
    /// 设定静图 codec(mediaConfigure codec=jpeg/png);
    /// 只接受 Jpeg/Png,其余归一为 None。
    pub fn set_still_image(&mut self, kind: Option<PayloadKind>) {
        self.still_image = kind.filter(|k| k.is_still_image());
    }
    pub fn still_image(&self) -> Option<PayloadKind> {
        self.still_image
    }
    pub fn policy(&self) -> QosPolicy {
        self.policy
    }
    pub fn tier(&self) -> BitrateTier {
        tier_for_policy(&self.policy)
    }
    pub fn stats(&self) -> MediaSenderStats {
        self.stats
    }
    pub fn waiting_keyframe(&self) -> bool {
        self.waiting_keyframe
    }

    /// 喂 QoS 采样(本地编码耗时/队列 + 对端反馈合并后),
    /// 返回新策略;调用方应用到编码器(或经 pump 自动应用)。
    pub fn on_qos_sample(&mut self, sample: QosSample, now_ms: i64) -> QosPolicy {
        self.policy = self.qos.on_sample(sample, now_ms);
        if self.policy.force_keyframe {
            self.pending_force_keyframe = true;
            self.waiting_keyframe = true;
        }
        self.policy
    }

    /// 处理主控反向控制消息(QoS 反馈/关键帧请求)。
    /// 未授权或 session 不符丢弃并计数,返回 Ok(None)。
    pub fn on_control_message(&mut self, frame: &[u8], now_ms: i64) -> Result<Option<QosPolicy>> {
        let Some(bytes) = self.control_reassembler.push(frame, now_ms)? else {
            return Ok(None);
        };
        let msg = decode_media_message(&bytes)?;
        let authorized = self
            .session
            .as_ref()
            .map(|s| s.session_id == msg.session_id())
            .unwrap_or(false);
        if !authorized {
            self.stats.dropped_unauthorized += 1;
            return Ok(None);
        }
        match msg {
            MediaMessage::QosFeedback { sample, .. } => {
                self.stats.feedback_applied += 1;
                Ok(Some(self.on_qos_sample(sample, now_ms)))
            }
            MediaMessage::KeyframeRequest { .. } => {
                self.stats.keyframe_requests += 1;
                self.waiting_keyframe = true;
                self.pending_force_keyframe = true;
                Ok(Some(self.policy))
            }
            MediaMessage::Frame(_) => Ok(None),
        }
    }

    fn drop(&mut self, reason: DropReason) -> FrameSendOutcome {
        match reason {
            DropReason::Unauthorized | DropReason::ChannelClosed => {
                self.stats.dropped_unauthorized += 1
            }
            DropReason::Backpressure => {
                self.stats.dropped_backpressure += 1;
                self.waiting_keyframe = true;
                self.pending_force_keyframe = true;
            }
            DropReason::FpsGate => self.stats.dropped_fps_gate += 1,
            DropReason::WaitingKeyframe => self.stats.dropped_waiting_keyframe += 1,
            DropReason::CodecMismatch | DropReason::RawNotAllowed | DropReason::TooLarge => {
                self.stats.dropped_codec += 1
            }
            DropReason::StaleSeq | DropReason::UnexpectedControl => {}
        }
        FrameSendOutcome::Dropped(reason)
    }

    /// 发送一帧已编码画面:授权 → codec → 背压/帧率判定 →
    /// 信封封装 → 分片 → DataChannel。
    /// 分片中途发送失败返回 Err 并置等待关键帧(已发分片
    /// 由对端重组器超时丢弃,不会拼出半帧)。
    pub fn send_encoded(
        &mut self,
        channel: &mut dyn DataChannel,
        frame: EncodedFrame,
        now_ms: i64,
    ) -> Result<FrameSendOutcome> {
        let Some(session) = &self.session else {
            return Ok(self.drop(DropReason::Unauthorized));
        };
        let session_id = session.session_id;
        if !channel.is_open() {
            return Ok(self.drop(DropReason::ChannelClosed));
        }
        if frame.payload.len() > MAX_MEDIA_PAYLOAD_BYTES {
            return Ok(self.drop(DropReason::TooLarge));
        }
        match frame.payload_kind {
            PayloadKind::RawBgra => {
                if !self.allow_raw_fallback {
                    return Ok(self.drop(DropReason::RawNotAllowed));
                }
            }
            PayloadKind::Bitstream(codec) => match self.negotiated {
                Some(n) if n.codec == codec => {}
                _ => return Ok(self.drop(DropReason::CodecMismatch)),
            },
            PayloadKind::Jpeg | PayloadKind::Png => {
                if self.still_image != Some(frame.payload_kind) {
                    return Ok(self.drop(DropReason::CodecMismatch));
                }
            }
        }
        // 静图每帧自包含:恒关键帧,不被 waiting_keyframe/
        // fps 门控吞掉(壳漏标 keyframe 也不黑屏)。
        let keyframe = frame.keyframe || frame.payload_kind.is_still_image();
        let envelope_bytes = MEDIA_HEADER_BYTES + frame.payload.len();
        let decision = decide_frame(
            &self.policy,
            &self.backpressure,
            channel.buffered_amount(),
            envelope_bytes,
            keyframe,
            self.waiting_keyframe,
            self.last_sent_ms.map(|t| now_ms - t),
        );
        match decision {
            FrameDecision::Send => {}
            FrameDecision::DropFpsGate => return Ok(self.drop(DropReason::FpsGate)),
            FrameDecision::DropBackpressure => return Ok(self.drop(DropReason::Backpressure)),
            FrameDecision::DropWaitingKeyframe => return Ok(self.drop(DropReason::WaitingKeyframe)),
        }
        let msg = MediaMessage::Frame(ReceivedFrame {
            session_id,
            payload_kind: frame.payload_kind,
            keyframe,
            display_id: frame.display_id,
            width: frame.width,
            height: frame.height,
            timestamp_ms: frame.timestamp_ms,
            sequence: frame.sequence,
            payload: frame.payload,
        });
        let bytes = encode_media_message(&msg)?;
        let msg_id = self.next_msg_id;
        self.next_msg_id = self.next_msg_id.wrapping_add(1).max(1);
        let fragments = fragment_envelope(&bytes, msg_id)?;
        let mut sent_bytes = 0usize;
        for frag in &fragments {
            if let Err(e) = channel.send(frag) {
                self.waiting_keyframe = true;
                self.pending_force_keyframe = true;
                return Err(e);
            }
            sent_bytes += frag.len();
        }
        self.stats.frames_sent += 1;
        self.stats.bytes_sent += sent_bytes as u64;
        self.stats.fragments_sent += fragments.len() as u64;
        self.last_sent_ms = Some(now_ms);
        if keyframe {
            self.waiting_keyframe = false;
            self.pending_force_keyframe = false;
        }
        Ok(FrameSendOutcome::Sent {
            fragments: fragments.len(),
            bytes: sent_bytes,
        })
    }

    /// 媒体泵单步:采集 → 应用 QoS 策略到编码器 → 编码
    /// (等待关键帧时强制) → 发送。未授权时不采集
    /// (授权前不启动截屏,与 C++ SessionController 同口径)。
    pub fn pump(
        &mut self,
        source: &mut dyn FrameSource,
        encoder: &mut dyn VideoEncoder,
        channel: &mut dyn DataChannel,
        now_ms: i64,
    ) -> Result<PumpOutcome> {
        if self.session.is_none() {
            self.stats.dropped_unauthorized += 1;
            return Ok(PumpOutcome::Dropped(DropReason::Unauthorized));
        }
        let Some(frame) = source.next_frame()? else {
            return Ok(PumpOutcome::NoFrame);
        };
        encoder.set_bitrate_bps(self.policy.bitrate_bps);
        encoder.set_fps(self.policy.fps);
        let force = self.pending_force_keyframe || self.policy.force_keyframe;
        let Some(encoded) = encoder.encode(&frame, &self.policy, force)? else {
            return Ok(PumpOutcome::EncoderBuffered);
        };
        match self.send_encoded(channel, encoded, now_ms)? {
            FrameSendOutcome::Sent { fragments, bytes } => {
                Ok(PumpOutcome::Sent { fragments, bytes })
            }
            FrameSendOutcome::Dropped(reason) => Ok(PumpOutcome::Dropped(reason)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PumpOutcome {
    NoFrame,
    EncoderBuffered,
    Sent { fragments: usize, bytes: usize },
    Dropped(DropReason),
}

// ---------------------------------------------------------------------
// 媒体接收端(主控)
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiveOutcome {
    Frame(ReceivedFrame),
    /// 分片未齐,继续等。
    PendingFragment,
    Dropped(DropReason),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaReceiverStats {
    pub frames_received: u64,
    pub dropped_unauthorized: u64,
    pub dropped_stale_seq: u64,
    pub dropped_codec: u64,
}

/// 媒体接收端:重组 → 解码 → 授权/序号/codec 校验。
pub struct MediaReceiver {
    session: Option<SessionInfo>,
    negotiated: Option<NegotiatedCodec>,
    allow_raw_fallback: bool,
    /// 显式选定的静图 codec,口径同 MediaSender。
    still_image: Option<PayloadKind>,
    reassembler: Reassembler,
    last_frame_seq: u64,
    stats: MediaReceiverStats,
}

impl MediaReceiver {
    pub fn new(negotiated: Option<NegotiatedCodec>, allow_raw_fallback: bool) -> Self {
        MediaReceiver {
            session: None,
            negotiated,
            allow_raw_fallback,
            still_image: None,
            reassembler: Reassembler::new(),
            last_frame_seq: 0,
            stats: MediaReceiverStats::default(),
        }
    }

    pub fn authorize(&mut self, session: SessionInfo) {
        self.session = Some(session);
        self.last_frame_seq = 0;
        self.reassembler = Reassembler::new();
    }

    pub fn revoke(&mut self) {
        self.session = None;
        self.reassembler = Reassembler::new();
    }

    pub fn is_authorized(&self) -> bool {
        self.session.is_some()
    }
    pub fn set_still_image(&mut self, kind: Option<PayloadKind>) {
        self.still_image = kind.filter(|k| k.is_still_image());
    }
    pub fn stats(&self) -> MediaReceiverStats {
        self.stats
    }
    pub fn last_frame_seq(&self) -> u64 {
        self.last_frame_seq
    }

    /// 喂一条 DataChannel 消息(单分片或整帧)。
    pub fn on_message(&mut self, frame: &[u8], now_ms: i64) -> Result<ReceiveOutcome> {
        let Some(bytes) = self.reassembler.push(frame, now_ms)? else {
            return Ok(ReceiveOutcome::PendingFragment);
        };
        let msg = decode_media_message(&bytes)?;
        let MediaMessage::Frame(received) = msg else {
            return Ok(ReceiveOutcome::Dropped(DropReason::UnexpectedControl));
        };
        let authorized = self
            .session
            .as_ref()
            .map(|s| s.session_id == received.session_id)
            .unwrap_or(false);
        if !authorized {
            self.stats.dropped_unauthorized += 1;
            return Ok(ReceiveOutcome::Dropped(DropReason::Unauthorized));
        }
        if received.sequence <= self.last_frame_seq {
            self.stats.dropped_stale_seq += 1;
            return Ok(ReceiveOutcome::Dropped(DropReason::StaleSeq));
        }
        match received.payload_kind {
            PayloadKind::RawBgra => {
                if !self.allow_raw_fallback {
                    self.stats.dropped_codec += 1;
                    return Ok(ReceiveOutcome::Dropped(DropReason::RawNotAllowed));
                }
            }
            PayloadKind::Bitstream(codec) => match self.negotiated {
                Some(n) if n.codec == codec => {}
                _ => {
                    self.stats.dropped_codec += 1;
                    return Ok(ReceiveOutcome::Dropped(DropReason::CodecMismatch));
                }
            },
            PayloadKind::Jpeg | PayloadKind::Png => {
                if self.still_image != Some(received.payload_kind) {
                    self.stats.dropped_codec += 1;
                    return Ok(ReceiveOutcome::Dropped(DropReason::CodecMismatch));
                }
            }
        }
        self.last_frame_seq = received.sequence;
        self.stats.frames_received += 1;
        Ok(ReceiveOutcome::Frame(received))
    }

    /// 排空通道并把完整帧交给 sink,返回交付帧数。
    pub fn pump(
        &mut self,
        channel: &mut dyn DataChannel,
        sink: &mut dyn FrameSink,
        now_ms: i64,
    ) -> Result<usize> {
        let mut delivered = 0;
        while let Some(frame) = channel.try_recv() {
            if let ReceiveOutcome::Frame(received) = self.on_message(&frame, now_ms)? {
                sink.on_frame(&received)?;
                delivered += 1;
            }
        }
        Ok(delivered)
    }

    /// 生成 QoS 反馈字节(经媒体通道反向发给被控端)。
    /// 未授权返回 Err,不产出字节。
    pub fn make_qos_feedback(&self, sample: QosSample) -> Result<Vec<u8>> {
        let session = self
            .session
            .as_ref()
            .ok_or(Error::Arg("no authorized session"))?;
        encode_media_message(&MediaMessage::QosFeedback {
            session_id: session.session_id,
            sample,
        })
    }

    /// 生成关键帧请求字节(解码失败/丢帧后恢复画面)。
    pub fn make_keyframe_request(&self) -> Result<Vec<u8>> {
        let session = self
            .session
            .as_ref()
            .ok_or(Error::Arg("no authorized session"))?;
        encode_media_message(&MediaMessage::KeyframeRequest {
            session_id: session.session_id,
            last_frame_seq: self.last_frame_seq,
        })
    }
}

// ---------------------------------------------------------------------
// 键鼠通道:注入抽象 + 主控发送 + 被控接收
// ---------------------------------------------------------------------

/// 输入注入抽象(平台实现:XTest/SendInput/CGEvent/无障碍/
/// Wayland portal;C++ 侧 llremote::InputInjector 是同一形状,
/// X11 真注入在那边)。只会收到 RemoteHost 门控通过的事件;
/// 标注/剪贴板事件也经此出口,平台实现自行路由到覆盖层/
/// 剪贴板(或拒绝并返回 Err,接收端计数不中断会话)。
pub trait InputInjector {
    fn inject(&mut self, event: &InputEvent) -> Result<()>;
    fn capability(&self) -> Capability;
    fn name(&self) -> &'static str;
}

/// 记录型注入器(loopback 断言用)。
#[derive(Debug)]
pub struct RecordingInjector {
    pub events: Vec<InputEvent>,
    capability: Capability,
}

impl RecordingInjector {
    pub fn new(capability: Capability) -> Self {
        RecordingInjector {
            events: Vec::new(),
            capability,
        }
    }
}

impl InputInjector for RecordingInjector {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        self.events.push(event.clone());
        Ok(())
    }
    fn capability(&self) -> Capability {
        self.capability
    }
    fn name(&self) -> &'static str {
        "recording"
    }
}

/// 日志型注入器:只记 log_summary(不含文本/剪贴板内容)。
#[derive(Debug)]
pub struct LogInjector {
    pub lines: Vec<String>,
    capability: Capability,
}

impl LogInjector {
    pub fn new(capability: Capability) -> Self {
        LogInjector {
            lines: Vec::new(),
            capability,
        }
    }
}

impl InputInjector for LogInjector {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        self.lines.push(event.log_summary());
        Ok(())
    }
    fn capability(&self) -> Capability {
        self.capability
    }
    fn name(&self) -> &'static str {
        "log"
    }
}

/// 把一批 RemoteMessage 按类别分通道发送:指针类输入走
/// pointer 通道,其余(信令/可靠输入)走 reliable 通道。
/// 返回实际发送条数;任一发送失败返回 Err(已发出的不回滚,
/// 可靠类失败调用方应断开会话重连,不静默丢按键)。
pub fn send_remote_messages(
    messages: &[RemoteMessage],
    reliable: &mut dyn DataChannel,
    pointer: &mut dyn DataChannel,
) -> Result<usize> {
    let mut sent = 0;
    for msg in messages {
        let bytes = msg.encode()?;
        let channel: &mut dyn DataChannel = match msg {
            RemoteMessage::Input(m) if m.event.is_pointer_class() => pointer,
            _ => reliable,
        };
        channel.send(&bytes)?;
        sent += 1;
    }
    Ok(sent)
}

/// 主控发一个键鼠事件:经 RemoteController 授权/能力/节流
/// 门控后分通道上线。未授权(无 Active 会话)返回 Err 且
/// 零字节上线;移动/滚轮被节流合并时返回 Ok(0),
/// 由 [`flush_controller_input`] 或 tick 冲刷。
pub fn send_input_event(
    controller: &mut RemoteController,
    event: InputEvent,
    now_ms: i64,
    reliable: &mut dyn DataChannel,
    pointer: &mut dyn DataChannel,
) -> Result<usize> {
    let outcome = controller.send_input(event, now_ms)?;
    send_remote_messages(&outcome.send, reliable, pointer)
}

/// 冲刷主控挂起的移动/滚轮并上线。
pub fn flush_controller_input(
    controller: &mut RemoteController,
    now_ms: i64,
    reliable: &mut dyn DataChannel,
    pointer: &mut dyn DataChannel,
) -> Result<usize> {
    let outcome = controller.flush_input(now_ms);
    send_remote_messages(&outcome.send, reliable, pointer)
}

#[derive(Debug, Default)]
pub struct HostInputOutcome {
    /// 实际注入条数。
    pub injected: usize,
    /// 丢弃原因(门控/注入器拒绝),供日志/UI。
    pub dropped: Vec<String>,
    /// 要发回主控的消息(Accept/Reject/End 等)。
    pub send: Vec<RemoteMessage>,
    /// 状态机事件(弹窗/指示/会话起止等,UI 消费)。
    pub events: Vec<HostEvent>,
}

/// 被控侧键鼠接收:DataChannel 字节 → RemoteMessage 解码 →
/// RemoteHost 授权门控 → InputInjector。
/// `authenticated_fingerprint` 必须来自传输层认证
/// (LinkAuth/DTLS 指纹),不能取消息内自报值(见 remote.rs)。
pub struct HostInputReceiver<I: InputInjector> {
    host: RemoteHost,
    injector: I,
    injected_total: u64,
    dropped_total: u64,
}

impl<I: InputInjector> HostInputReceiver<I> {
    pub fn new(host: RemoteHost, injector: I) -> Self {
        HostInputReceiver {
            host,
            injector,
            injected_total: 0,
            dropped_total: 0,
        }
    }

    pub fn host(&self) -> &RemoteHost {
        &self.host
    }
    pub fn host_mut(&mut self) -> &mut RemoteHost {
        &mut self.host
    }
    pub fn injector(&self) -> &I {
        &self.injector
    }
    pub fn injector_mut(&mut self) -> &mut I {
        &mut self.injector
    }
    pub fn injected_total(&self) -> u64 {
        self.injected_total
    }
    pub fn dropped_total(&self) -> u64 {
        self.dropped_total
    }

    /// 处理一条通道消息。畸形字节返回 Err(丢弃该条,
    /// 会话不受影响);门控丢弃记入 outcome.dropped。
    pub fn on_message(
        &mut self,
        bytes: &[u8],
        authenticated_fingerprint: &str,
        now_ms: i64,
    ) -> Result<HostInputOutcome> {
        let msg = RemoteMessage::decode(bytes)?;
        let outcome = self.host.on_message(authenticated_fingerprint, msg, now_ms);
        let mut result = HostInputOutcome {
            send: outcome.send,
            events: outcome.events,
            ..Default::default()
        };
        // 先把 Input 事件摘出来再注入,避免借用冲突;
        // events 里保留原事件供 UI/日志消费。
        let inputs: Vec<InputEvent> = result
            .events
            .iter()
            .filter_map(|e| match e {
                HostEvent::Input(ev) => Some(ev.clone()),
                _ => None,
            })
            .collect();
        for event in &result.events {
            if let HostEvent::InputDropped { reason, .. } = event {
                result.dropped.push((*reason).to_string());
                self.dropped_total += 1;
            }
        }
        for event in inputs {
            // 纵深防御:注入器能力不足(如 ViewOnly 平台)
            // 即使状态机放行也拒绝,不静默吞掉。
            if event.requires_input_capability() && !self.injector.capability().allows_input() {
                result
                    .dropped
                    .push("injector capability forbids input".into());
                self.dropped_total += 1;
                continue;
            }
            match self.injector.inject(&event) {
                Ok(()) => {
                    result.injected += 1;
                    self.injected_total += 1;
                }
                Err(e) => {
                    result.dropped.push(format!("injector refused: {e}"));
                    self.dropped_total += 1;
                }
            }
        }
        Ok(result)
    }

    /// 排空一条通道并逐条处理,合并 outcome。
    pub fn pump(
        &mut self,
        channel: &mut dyn DataChannel,
        authenticated_fingerprint: &str,
        now_ms: i64,
    ) -> Result<HostInputOutcome> {
        let mut total = HostInputOutcome::default();
        while let Some(bytes) = channel.try_recv() {
            let mut one = self.on_message(&bytes, authenticated_fingerprint, now_ms)?;
            total.injected += one.injected;
            total.dropped.append(&mut one.dropped);
            total.send.append(&mut one.send);
            total.events.append(&mut one.events);
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{
        ControllerConfig, DisplayInfo, HostConfig, Modifiers, MouseButton, Permissions,
        RequestOptions,
    };
    use crate::remote_media::{negotiate_codec, CodecSupport};
    use std::collections::HashSet;

    fn fp(c: char) -> String {
        std::iter::repeat(c).take(64).collect()
    }
    fn host_fp() -> String {
        fp('a')
    }
    fn ctrl_fp() -> String {
        fp('b')
    }

    fn make_host(capability: Capability) -> RemoteHost {
        let mut cfg = HostConfig::new(&host_fp(), "桌面机", capability);
        cfg.allowed_permissions = Permissions::all();
        cfg.displays = vec![DisplayInfo {
            id: 0,
            width_px: 1920,
            height_px: 1080,
            scale_milli: 1000,
            primary: true,
        }];
        let paired: HashSet<String> = [ctrl_fp()].into_iter().collect();
        RemoteHost::new(cfg, Box::new(paired)).unwrap()
    }

    fn make_controller() -> RemoteController {
        RemoteController::new(ControllerConfig::new(&ctrl_fp(), "手机")).unwrap()
    }

    fn negotiated_h264() -> NegotiatedCodec {
        let host = [(
            VideoCodec::H264,
            CodecSupport {
                encode_hw: true,
                encode_sw: false,
                decode_hw: false,
                decode_sw: false,
                sw_encode_perf_ok: false,
            },
        )];
        let ctrl = [(
            VideoCodec::H264,
            CodecSupport {
                encode_hw: false,
                encode_sw: false,
                decode_hw: true,
                decode_sw: true,
                sw_encode_perf_ok: false,
            },
        )];
        negotiate_codec(&host, &ctrl, None, false).unwrap()
    }

    fn session(id: u64) -> SessionInfo {
        SessionInfo {
            session_id: id,
            peer_fingerprint: ctrl_fp(),
            peer_name: "手机".into(),
            capability: Capability::FullControl,
            permissions: Permissions::all(),
            started_ms: 0,
            unattended: false,
            safety_code: "123456".into(),
        }
    }

    fn raw_frame(seq: u64, keyframe: bool, payload_len: usize) -> EncodedFrame {
        EncodedFrame {
            payload_kind: PayloadKind::RawBgra,
            keyframe,
            display_id: 0,
            width: 320,
            height: 240,
            timestamp_ms: seq as i64 * 33,
            sequence: seq,
            payload: vec![(seq & 0xff) as u8; payload_len],
        }
    }

    /// 经 loopback 信令通道建会话:申请→授权→接受,
    /// 返回 (被控接收器, 主控, reliable 对, pointer 对)。
    #[allow(clippy::type_complexity)]
    fn established_loopback() -> (
        HostInputReceiver<RecordingInjector>,
        RemoteController,
        (LoopbackDataChannel, LoopbackDataChannel),
        (LoopbackDataChannel, LoopbackDataChannel),
    ) {
        let mut receiver = HostInputReceiver::new(
            make_host(Capability::FullControl),
            RecordingInjector::new(Capability::FullControl),
        );
        let mut controller = make_controller();
        let (mut ctrl_rel, mut host_rel) =
            LoopbackDataChannel::pair(DataChannelConfig::input_reliable());
        let pointer = LoopbackDataChannel::pair(DataChannelConfig::input_pointer());
        // 信令只走可靠通道,指针通道仅作 send_remote_messages 占位。
        let (mut dummy_ptr, _dummy_peer) =
            LoopbackDataChannel::pair(DataChannelConfig::input_pointer());

        let out = controller
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::all()),
                1_000,
            )
            .unwrap();
        send_remote_messages(&out.send, &mut ctrl_rel, &mut dummy_ptr).unwrap();
        let outcome = receiver.pump(&mut host_rel, &ctrl_fp(), 1_100).unwrap();
        assert!(matches!(outcome.events[0], HostEvent::RequestReceived(_)));
        let accept = receiver.host_mut().accept(1_200).unwrap();
        send_remote_messages(&accept.send, &mut host_rel, &mut dummy_ptr).unwrap();
        let bytes = ctrl_rel.try_recv().unwrap();
        let msg = RemoteMessage::decode(&bytes).unwrap();
        let out = controller.on_message(&host_fp(), msg, 1_300);
        assert!(controller.is_active(), "events: {:?}", out.events);
        (receiver, controller, (ctrl_rel, host_rel), pointer)
    }

    #[test]
    fn loopback_frame_and_input_roundtrip() {
        let (
            mut receiver,
            mut controller,
            (mut ctrl_rel, mut host_rel),
            (mut ctrl_ptr, mut host_ptr),
        ) = established_loopback();
        let host_session = receiver.host().session_info().unwrap();
        let ctrl_session = controller.session_info().unwrap();
        assert_eq!(host_session.session_id, ctrl_session.session_id);

        // 媒体:合成采集 320x240 原始帧(307200B > 64KiB,必分片)
        // → 协商 H264(原始兜底显式放行) → 信封 → 分片 → DC
        // → 重组 → 校验 → 记录 sink。
        let negotiated = negotiated_h264();
        let mut sender = MediaSender::new(
            Some(negotiated),
            320,
            240,
            30,
            BackpressureConfig::default(),
            true,
        )
        .unwrap();
        sender.authorize(host_session);
        let mut media_receiver = MediaReceiver::new(Some(negotiated), true);
        media_receiver.authorize(ctrl_session);
        let (mut host_media, mut ctrl_media) =
            LoopbackDataChannel::pair(DataChannelConfig::media());
        let mut source = SyntheticFrameSource::new(320, 240).with_frame_count(2);
        let mut encoder = PassthroughEncoder;
        let out = sender
            .pump(&mut source, &mut encoder, &mut host_media, 2_000)
            .unwrap();
        let PumpOutcome::Sent { fragments, .. } = out else {
            panic!("expected sent, got {out:?}");
        };
        assert!(fragments > 1, "307200B raw frame must fragment");
        let mut sink = RecordingFrameSink::default();
        let delivered = media_receiver
            .pump(&mut ctrl_media, &mut sink, 2_010)
            .unwrap();
        assert_eq!(delivered, 1);
        assert_eq!(sink.frames[0].sequence, 1);
        assert!(sink.frames[0].keyframe);
        assert_eq!(sink.frames[0].payload.len(), 320 * 240 * 4);
        // 合成图案首字节 = seq*31。
        assert_eq!(sink.frames[0].payload[0], 31);

        // 键鼠:移动走指针通道,按键/文本走可靠通道,
        // 被控解码→门控→记录注入器,事件逐一相等。
        let move_ev = InputEvent::MouseMove {
            display_id: 0,
            x: 500_000,
            y: 250_000,
        };
        let key_ev = InputEvent::Key {
            code: (0x07 << 16) | 0x04,
            pressed: true,
            modifiers: Modifiers::CTRL,
        };
        let text_ev = InputEvent::TextInput {
            text: "你好".into(),
        };
        send_input_event(
            &mut controller,
            move_ev.clone(),
            3_000,
            &mut ctrl_rel,
            &mut ctrl_ptr,
        )
        .unwrap();
        send_input_event(
            &mut controller,
            key_ev.clone(),
            3_010,
            &mut ctrl_rel,
            &mut ctrl_ptr,
        )
        .unwrap();
        send_input_event(
            &mut controller,
            text_ev.clone(),
            3_020,
            &mut ctrl_rel,
            &mut ctrl_ptr,
        )
        .unwrap();
        assert_eq!(host_ptr.queued_messages(), 1, "move on pointer channel");
        assert_eq!(
            host_rel.queued_messages(),
            2,
            "key+text on reliable channel"
        );
        let mut injected = 0;
        injected += receiver
            .pump(&mut host_ptr, &ctrl_fp(), 3_100)
            .unwrap()
            .injected;
        injected += receiver
            .pump(&mut host_rel, &ctrl_fp(), 3_110)
            .unwrap()
            .injected;
        assert_eq!(injected, 3);
        assert_eq!(receiver.injector().events, vec![move_ev, key_ev, text_ev]);
    }

    #[test]
    fn unauthorized_media_and_input_dropped() {
        // 媒体发送端未授权:不采集、不上线。
        let negotiated = negotiated_h264();
        let mut sender = MediaSender::new(
            Some(negotiated),
            320,
            240,
            30,
            BackpressureConfig::default(),
            true,
        )
        .unwrap();
        let (mut host_media, mut ctrl_media) =
            LoopbackDataChannel::pair(DataChannelConfig::media());
        let mut source = SyntheticFrameSource::new(64, 48);
        let mut encoder = PassthroughEncoder;
        let out = sender
            .pump(&mut source, &mut encoder, &mut host_media, 1_000)
            .unwrap();
        assert_eq!(out, PumpOutcome::Dropped(DropReason::Unauthorized));
        assert_eq!(ctrl_media.queued_messages(), 0);
        assert_eq!(sender.stats().dropped_unauthorized, 1);

        // 发送端已授权、接收端未授权:帧到对端被丢弃。
        sender.authorize(session(42));
        let out = sender
            .send_encoded(&mut host_media, raw_frame(1, true, 100), 1_100)
            .unwrap();
        assert!(matches!(out, FrameSendOutcome::Sent { .. }));
        let mut media_receiver = MediaReceiver::new(Some(negotiated), true);
        let mut sink = RecordingFrameSink::default();
        assert_eq!(
            media_receiver
                .pump(&mut ctrl_media, &mut sink, 1_200)
                .unwrap(),
            0
        );
        assert_eq!(media_receiver.stats().dropped_unauthorized, 1);
        // session_id 不符同样丢弃。
        media_receiver.authorize(session(99));
        sender
            .send_encoded(&mut host_media, raw_frame(2, true, 100), 1_300)
            .unwrap();
        assert_eq!(
            media_receiver
                .pump(&mut ctrl_media, &mut sink, 1_400)
                .unwrap(),
            0
        );
        assert_eq!(media_receiver.stats().dropped_unauthorized, 2);
        // revoke 后发送端立即停发。
        sender.revoke();
        let out = sender
            .send_encoded(&mut host_media, raw_frame(3, true, 100), 1_500)
            .unwrap();
        assert_eq!(out, FrameSendOutcome::Dropped(DropReason::Unauthorized));

        // 键鼠:主控未建会话 send_input 报错且零字节上线。
        let mut controller = make_controller();
        let (mut ctrl_rel, mut host_rel) =
            LoopbackDataChannel::pair(DataChannelConfig::input_reliable());
        let (mut ctrl_ptr, _host_ptr) =
            LoopbackDataChannel::pair(DataChannelConfig::input_pointer());
        let err = send_input_event(
            &mut controller,
            InputEvent::Key {
                code: (0x07 << 16) | 0x04,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            2_000,
            &mut ctrl_rel,
            &mut ctrl_ptr,
        );
        assert!(err.is_err());
        assert_eq!(host_rel.queued_messages(), 0);

        // 伪造输入直达未授权被控端:门控丢弃,注入器零事件。
        let mut receiver = HostInputReceiver::new(
            make_host(Capability::FullControl),
            RecordingInjector::new(Capability::FullControl),
        );
        let forged = RemoteMessage::Input(crate::remote::InputEventMsg {
            session_id: 42,
            seq: 1,
            event: InputEvent::MouseButton {
                display_id: 0,
                x: 0,
                y: 0,
                button: MouseButton::Left,
                pressed: true,
                click_count: 1,
            },
        });
        ctrl_rel.send(&forged.encode().unwrap()).unwrap();
        let outcome = receiver.pump(&mut host_rel, &ctrl_fp(), 2_100).unwrap();
        assert_eq!(outcome.injected, 0);
        assert_eq!(outcome.dropped, vec!["no matching session".to_string()]);
        assert!(receiver.injector().events.is_empty());
    }

    #[test]
    fn backpressure_drops_until_keyframe() {
        let negotiated = negotiated_h264();
        let cfg = BackpressureConfig {
            high_water_bytes: 10_000,
            hard_cap_bytes: 100_000,
        };
        let mut sender = MediaSender::new(Some(negotiated), 320, 240, 30, cfg, true).unwrap();
        sender.authorize(session(7));
        let mut receiver = MediaReceiver::new(Some(negotiated), true);
        receiver.authorize(session(7));
        let (mut host_media, mut ctrl_media) =
            LoopbackDataChannel::pair(DataChannelConfig::media());

        // 关键帧 20KB 上线但对端不消费,buffered 超高水位。
        let out = sender
            .send_encoded(&mut host_media, raw_frame(1, true, 20_000), 1_000)
            .unwrap();
        assert!(matches!(out, FrameSendOutcome::Sent { .. }));
        assert!(host_media.buffered_amount() >= cfg.high_water_bytes);
        // 非关键帧被背压丢弃,并进入等待关键帧。
        let out = sender
            .send_encoded(&mut host_media, raw_frame(2, false, 1_000), 1_100)
            .unwrap();
        assert_eq!(out, FrameSendOutcome::Dropped(DropReason::Backpressure));
        assert!(sender.waiting_keyframe());
        // 对端排空后,非关键帧仍丢(不可解码),关键帧放行恢复。
        let mut sink = RecordingFrameSink::default();
        assert_eq!(receiver.pump(&mut ctrl_media, &mut sink, 1_200).unwrap(), 1);
        let out = sender
            .send_encoded(&mut host_media, raw_frame(3, false, 1_000), 1_300)
            .unwrap();
        assert_eq!(out, FrameSendOutcome::Dropped(DropReason::WaitingKeyframe));
        let out = sender
            .send_encoded(&mut host_media, raw_frame(4, true, 1_000), 1_400)
            .unwrap();
        assert!(matches!(out, FrameSendOutcome::Sent { .. }));
        assert!(!sender.waiting_keyframe());
        assert_eq!(receiver.pump(&mut ctrl_media, &mut sink, 1_500).unwrap(), 1);
        assert_eq!(sink.frames[1].sequence, 4);
        assert_eq!(sender.stats().dropped_backpressure, 1);
        assert_eq!(sender.stats().dropped_waiting_keyframe, 1);

        // 硬上限:积压达 hard_cap 时关键帧也丢。
        let mut sender2 = MediaSender::new(Some(negotiated), 320, 240, 30, cfg, true).unwrap();
        sender2.authorize(session(7));
        let (mut host2, _ctrl2) = LoopbackDataChannel::pair(DataChannelConfig::media());
        sender2
            .send_encoded(&mut host2, raw_frame(1, true, 60_000), 1_000)
            .unwrap();
        sender2
            .send_encoded(&mut host2, raw_frame(2, true, 60_000), 1_100)
            .unwrap();
        assert!(host2.buffered_amount() >= cfg.hard_cap_bytes);
        let out = sender2
            .send_encoded(&mut host2, raw_frame(3, true, 1_000), 1_200)
            .unwrap();
        assert_eq!(out, FrameSendOutcome::Dropped(DropReason::Backpressure));
    }

    #[test]
    fn qos_tiers_decisions_and_feedback_loop() {
        // 档位映射。
        let policy = |bitrate_bps, fps| QosPolicy {
            bitrate_bps,
            fps,
            scale_divisor: 1,
            force_keyframe: false,
        };
        assert_eq!(tier_for_policy(&policy(300_000, 5)), BitrateTier::Static);
        assert_eq!(tier_for_policy(&policy(500_000, 15)), BitrateTier::Low);
        assert_eq!(tier_for_policy(&policy(1_500_000, 30)), BitrateTier::Medium);
        assert_eq!(tier_for_policy(&policy(4_000_000, 30)), BitrateTier::High);
        assert_eq!(tier_for_policy(&policy(10_000_000, 60)), BitrateTier::Ultra);

        // 纯判定:帧率门控 / 关键帧越过高水位 / 硬上限全丢。
        let cfg = BackpressureConfig {
            high_water_bytes: 10_000,
            hard_cap_bytes: 100_000,
        };
        let p = policy(2_000_000, 30);
        assert_eq!(
            decide_frame(&p, &cfg, 0, 1_000, false, false, Some(10)),
            FrameDecision::DropFpsGate
        );
        assert_eq!(
            decide_frame(&p, &cfg, 0, 1_000, false, false, Some(40)),
            FrameDecision::Send
        );
        assert_eq!(
            decide_frame(&p, &cfg, 50_000, 1_000, true, true, Some(1)),
            FrameDecision::Send
        );
        assert_eq!(
            decide_frame(&p, &cfg, 100_000, 1_000, true, false, None),
            FrameDecision::DropBackpressure
        );

        // 反馈闭环:主控报坏网络 → 被控 QoS 降码率降帧;
        // 关键帧请求 → 等待关键帧。
        let negotiated = negotiated_h264();
        let mut sender = MediaSender::new(
            Some(negotiated),
            1920,
            1080,
            60,
            BackpressureConfig::default(),
            true,
        )
        .unwrap();
        sender.authorize(session(7));
        let mut receiver = MediaReceiver::new(Some(negotiated), true);
        receiver.authorize(session(7));
        let before = sender.policy();
        let feedback = receiver
            .make_qos_feedback(QosSample {
                rtt_ms: 400,
                loss_permille: 100,
                encode_ms: 3,
                queued_frames: 5,
                changed_permille: 500,
            })
            .unwrap();
        let after = sender
            .on_control_message(&feedback, 10_000)
            .unwrap()
            .unwrap();
        assert!(after.bitrate_bps < before.bitrate_bps);
        assert_eq!(after.fps, 30);
        assert_eq!(sender.stats().feedback_applied, 1);
        let kf = receiver.make_keyframe_request().unwrap();
        sender.on_control_message(&kf, 10_100).unwrap();
        assert!(sender.waiting_keyframe());
        assert_eq!(sender.stats().keyframe_requests, 1);
        // 未授权接收端不产出反馈字节。
        let unauth = MediaReceiver::new(Some(negotiated), true);
        assert!(unauth
            .make_qos_feedback(QosSample {
                rtt_ms: 1,
                loss_permille: 0,
                encode_ms: 1,
                queued_frames: 0,
                changed_permille: 1,
            })
            .is_err());
    }

    #[test]
    fn codec_mismatch_and_raw_gate() {
        let negotiated = negotiated_h264();
        // 原始帧未放行时丢弃。
        let mut sender = MediaSender::new(
            Some(negotiated),
            320,
            240,
            30,
            BackpressureConfig::default(),
            false,
        )
        .unwrap();
        sender.authorize(session(7));
        let (mut host_media, mut ctrl_media) =
            LoopbackDataChannel::pair(DataChannelConfig::media());
        let out = sender
            .send_encoded(&mut host_media, raw_frame(1, true, 100), 1_000)
            .unwrap();
        assert_eq!(out, FrameSendOutcome::Dropped(DropReason::RawNotAllowed));
        // 与协商不符的码流(VP9 ≠ H264)丢弃。
        let mut vp9 = raw_frame(2, true, 100);
        vp9.payload_kind = PayloadKind::Bitstream(VideoCodec::Vp9);
        let out = sender.send_encoded(&mut host_media, vp9, 1_100).unwrap();
        assert_eq!(out, FrameSendOutcome::Dropped(DropReason::CodecMismatch));
        // 协商一致的码流放行,接收端同口径校验。
        let mut h264 = raw_frame(3, true, 100);
        h264.payload_kind = PayloadKind::Bitstream(VideoCodec::H264);
        let out = sender.send_encoded(&mut host_media, h264, 1_200).unwrap();
        assert!(matches!(out, FrameSendOutcome::Sent { .. }));
        let mut receiver = MediaReceiver::new(Some(negotiated), false);
        receiver.authorize(session(7));
        let mut sink = RecordingFrameSink::default();
        assert_eq!(receiver.pump(&mut ctrl_media, &mut sink, 1_300).unwrap(), 1);
        assert_eq!(
            sink.frames[0].payload_kind,
            PayloadKind::Bitstream(VideoCodec::H264)
        );
        // 重放旧序号帧丢弃。
        let mut replay = raw_frame(3, true, 100);
        replay.payload_kind = PayloadKind::Bitstream(VideoCodec::H264);
        sender.send_encoded(&mut host_media, replay, 1_400).unwrap();
        assert_eq!(receiver.pump(&mut ctrl_media, &mut sink, 1_500).unwrap(), 0);
        assert_eq!(receiver.stats().dropped_stale_seq, 1);
    }

    #[test]
    fn media_envelope_roundtrip_and_malformed() {
        let frame = MediaMessage::Frame(ReceivedFrame {
            session_id: 7,
            payload_kind: PayloadKind::Bitstream(VideoCodec::Av1),
            keyframe: true,
            display_id: 1,
            width: 1920,
            height: 1080,
            timestamp_ms: 123_456,
            sequence: 9,
            payload: vec![1, 2, 3],
        });
        assert_eq!(
            decode_media_message(&encode_media_message(&frame).unwrap()).unwrap(),
            frame
        );
        let feedback = MediaMessage::QosFeedback {
            session_id: 7,
            sample: QosSample {
                rtt_ms: 30,
                loss_permille: 5,
                encode_ms: 3,
                queued_frames: 0,
                changed_permille: 500,
            },
        };
        assert_eq!(
            decode_media_message(&encode_media_message(&feedback).unwrap()).unwrap(),
            feedback
        );
        let good = encode_media_message(&frame).unwrap();
        let mut bad = good.clone();
        bad[0] = b'X';
        assert!(decode_media_message(&bad).is_err());
        let mut bad = good.clone();
        bad[41] = 0b10; // 保留 flag
        assert!(decode_media_message(&bad).is_err());
        assert!(decode_media_message(&good[..good.len() - 1]).is_err());
        let mut trailing = good;
        trailing.push(0);
        assert!(decode_media_message(&trailing).is_err());
    }

    #[test]
    fn fragmented_frame_out_of_order_delivery() {
        let negotiated = negotiated_h264();
        let mut sender = MediaSender::new(
            Some(negotiated),
            320,
            240,
            30,
            BackpressureConfig {
                high_water_bytes: 10 * 1024 * 1024,
                hard_cap_bytes: 20 * 1024 * 1024,
            },
            true,
        )
        .unwrap();
        sender.authorize(session(7));
        let mut receiver = MediaReceiver::new(Some(negotiated), true);
        receiver.authorize(session(7));
        let (mut host_media, mut ctrl_media) =
            LoopbackDataChannel::pair(DataChannelConfig::media());
        sender
            .send_encoded(&mut host_media, raw_frame(1, true, 200_000), 1_000)
            .unwrap();
        // 收集全部分片,逆序喂给接收端。
        let mut fragments = Vec::new();
        while let Some(f) = ctrl_media.try_recv() {
            assert!(f.len() <= MAX_FRAME_BYTES);
            fragments.push(f);
        }
        assert!(fragments.len() > 1);
        let mut outcome = ReceiveOutcome::PendingFragment;
        for f in fragments.iter().rev() {
            outcome = receiver.on_message(f, 1_100).unwrap();
        }
        let ReceiveOutcome::Frame(frame) = outcome else {
            panic!("expected complete frame, got {outcome:?}");
        };
        assert_eq!(frame.payload.len(), 200_000);
    }

    #[test]
    fn log_injector_never_records_text_content() {
        let mut injector = LogInjector::new(Capability::FullControl);
        injector
            .inject(&InputEvent::TextInput {
                text: "secret-text".into(),
            })
            .unwrap();
        assert_eq!(injector.lines, vec!["text_input 11B".to_string()]);
    }
    /// 假编码器:可设定失败次数,产出声明 codec 的假码流。
    struct FakeEncoder {
        codec: VideoCodec,
        hw: bool,
        fail_remaining: u32,
        forced_keyframes: u32,
    }
    impl VideoEncoder for FakeEncoder {
        fn encode(
            &mut self,
            frame: &CapturedFrame,
            _policy: &QosPolicy,
            force_keyframe: bool,
        ) -> Result<Option<EncodedFrame>> {
            if self.fail_remaining > 0 {
                self.fail_remaining -= 1;
                return Err(Error::Io("fake encoder failure".into()));
            }
            if force_keyframe {
                self.forced_keyframes += 1;
            }
            Ok(Some(EncodedFrame {
                payload_kind: PayloadKind::Bitstream(self.codec),
                keyframe: force_keyframe,
                display_id: frame.display_id,
                width: frame.width,
                height: frame.height,
                timestamp_ms: frame.timestamp_ms,
                sequence: frame.sequence,
                payload: vec![0xAA; 16],
            }))
        }
        fn name(&self) -> &'static str {
            "fake"
        }
        fn codec(&self) -> Option<VideoCodec> {
            Some(self.codec)
        }
        fn is_hardware(&self) -> bool {
            self.hw
        }
    }

    fn tier(codec: VideoCodec, hw: bool) -> NegotiatedCodec {
        NegotiatedCodec {
            codec,
            encode_hw: hw,
            decode_hw: false,
        }
    }

    #[test]
    fn fallback_encoder_hw_failure_retries_on_sw_vp9() {
        use crate::remote_media::{encoder_chain, CodecSupport};
        let sup = |ehw: bool, esw: bool, perf: bool| CodecSupport {
            encode_hw: ehw,
            encode_sw: esw,
            decode_hw: false,
            decode_sw: true,
            sw_encode_perf_ok: perf,
        };
        let host = [
            (VideoCodec::H264, sup(true, false, false)),
            (VideoCodec::Vp9, sup(false, true, true)),
            (VideoCodec::Vp8, sup(false, true, true)),
        ];
        let ctrl = [
            (VideoCodec::H264, sup(false, false, false)),
            (VideoCodec::Vp9, sup(false, false, false)),
            (VideoCodec::Vp8, sup(false, false, false)),
        ];
        let chain = encoder_chain(&host, &ctrl, None, false);
        let mut enc = FallbackEncoder::new(
            chain,
            vec![
                (
                    tier(VideoCodec::H264, true),
                    Box::new(FakeEncoder {
                        codec: VideoCodec::H264,
                        hw: true,
                        fail_remaining: 1,
                        forced_keyframes: 0,
                    }) as Box<dyn VideoEncoder>,
                ),
                (
                    tier(VideoCodec::Vp9, false),
                    Box::new(FakeEncoder {
                        codec: VideoCodec::Vp9,
                        hw: false,
                        fail_remaining: 0,
                        forced_keyframes: 0,
                    }) as Box<dyn VideoEncoder>,
                ),
                // VP8 档故意不注入实例:再降级时应跳过并上抛。
            ],
        )
        .unwrap();
        assert_eq!(enc.current().codec, VideoCodec::H264);
        let frame = SyntheticFrameSource::new(64, 64)
            .next_frame()
            .unwrap()
            .unwrap();
        let policy = VideoQos::new(VideoCodec::H264, 64, 64, 30).policy();
        let out = enc.encode(&frame, &policy, false).unwrap().unwrap();
        assert_eq!(out.payload_kind, PayloadKind::Bitstream(VideoCodec::Vp9));
        assert!(out.keyframe, "switch must force keyframe");
        assert_eq!(enc.take_pending_switch().unwrap().codec, VideoCodec::Vp9);
        assert_eq!(enc.switches(), 1);
    }

    #[test]
    fn fallback_encoder_chain_exhausted_surfaces_error() {
        let mut enc = FallbackEncoder::new(
            vec![tier(VideoCodec::Vp8, false)],
            vec![(
                tier(VideoCodec::Vp8, false),
                Box::new(FakeEncoder {
                    codec: VideoCodec::Vp8,
                    hw: false,
                    fail_remaining: 99,
                    forced_keyframes: 0,
                }) as Box<dyn VideoEncoder>,
            )],
        )
        .unwrap();
        let frame = SyntheticFrameSource::new(64, 64)
            .next_frame()
            .unwrap()
            .unwrap();
        let policy = VideoQos::new(VideoCodec::Vp8, 64, 64, 30).policy();
        assert!(enc.encode(&frame, &policy, false).is_err());
        // 空链/无实例构造即报错,不假装可用。
        assert!(FallbackEncoder::new(vec![], vec![]).is_err());
        assert!(FallbackEncoder::new(vec![tier(VideoCodec::Vp8, false)], vec![]).is_err());
    }
}
