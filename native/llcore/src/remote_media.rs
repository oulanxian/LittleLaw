//! remote_media 远控媒体策略层(sans-IO,平台无关)。
//!
//! 借鉴 RustDesk 的**设计思想**(AGPL-3.0,只借鉴不抄代码,本模块
//! 为原创实现):编解码能力协商、按延迟/丢包自适应码率与帧率、
//! 剪贴板防回环、键盘 Map/Translate 双模式。LittleLaw 与 RustDesk
//! 的定位差异决定了取舍:我们是**已配对设备间的协助**,媒体走现有
//! WebRTC 链路(不是自研 UDP/TCP 媒体协议),所以:
//!
//! - 编解码只在 WebRTC 可承载的集合里选(VP8/VP9/H264/AV1);
//!   H265 标 `webrtc_ok=false`,除非将来上自研传输否则不选。
//! - QoS 是给平台编码器/WebRTC sender 的**建议值**(码率上限、
//!   帧率、分辨率缩放),与 WebRTC 自带 GCC 拥塞控制叠加时取更
//!   保守者,不与之打架:本层负责屏幕内容感知(静态画面降帧、
//!   编码耗时超帧间隔降分辨率),网络拥塞仍以 GCC 为主、本层
//!   延迟梯度为辅。
//! - 剪贴板文件格式与文本格式**分开授权**(RustDesk 曾因文件
//!   剪贴板未校验文件传输权限出过 CVE,教训:每个格式在入向
//!   都要按对应权限再校验,不依赖主控自觉)。
//!
//! 本模块不持有 socket/编码器:输入是平台层上报的采样,输出是
//! 策略值,由平台层应用到编码器(硬编优先、VRAM 纹理直编优先,
//! 见方案 §5.3)。

use crate::remote::{ClipboardFormat, Permissions, MAX_CLIPBOARD_BYTES};

// ---------------------------------------------------------------------
// 编解码协商
// ---------------------------------------------------------------------

/// 远控视频编解码。判别值与 remote-desktop `Codec` 对齐的超集
/// (那边 H264/H265/Vp9/Av1/RawBgra;这里补 Vp8 低端兜底)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    Vp8 = 0,
    Vp9 = 1,
    Av1 = 2,
    H264 = 3,
    H265 = 4,
}

impl VideoCodec {
    /// 能否承载在现有 WebRTC 视频轨上。H265 在主流 WebRTC 实现
    /// 里支持碎片化,默认不走;其余四种均可。
    pub fn webrtc_ok(self) -> bool {
        self != VideoCodec::H265
    }

    /// 同码率下画质效率粗排(越大越省码率),仅用于 QoS 码率
    /// 天花板换算,不是精确模型。
    pub fn efficiency_permille(self) -> u32 {
        match self {
            VideoCodec::Vp8 => 800,
            VideoCodec::H264 => 1000,
            VideoCodec::Vp9 => 1150,
            VideoCodec::H265 => 1300,
            VideoCodec::Av1 => 1400,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            VideoCodec::Vp8 => "vp8",
            VideoCodec::Vp9 => "vp9",
            VideoCodec::Av1 => "av1",
            VideoCodec::H264 => "h264",
            VideoCodec::H265 => "h265",
        }
    }
}

/// 一端对单个编解码的支持声明(能力探测结果,由平台层填充:
/// 硬编/硬解来自 VideoToolbox/MediaFoundation/VAAPI/NVENC/
/// MediaCodec 枚举,软编/软解来自 libvpx/软件 AV1 是否打包)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CodecSupport {
    pub encode_hw: bool,
    pub encode_sw: bool,
    pub decode_hw: bool,
    pub decode_sw: bool,
    /// 软编性能门:AV1/VP9 软编在低端机上会把 CPU 打满,平台层
    /// 应实测一帧编码耗时后置位(借鉴 RustDesk 的 test_av1
    /// 性能门思想:测过才启用,结果缓存)。未测/不达标为 false,
    /// 协商时软 AV1/VP9 不入选(硬编不受此限)。
    pub sw_encode_perf_ok: bool,
}

impl CodecSupport {
    pub fn can_encode(self) -> bool {
        self.encode_hw || (self.encode_sw && self.sw_encode_perf_ok)
    }
    pub fn can_decode(self) -> bool {
        self.decode_hw || self.decode_sw
    }
}

/// 协商结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegotiatedCodec {
    pub codec: VideoCodec,
    /// 被控端是否走硬件编码(VRAM 纹理直编亦属此类)。
    pub encode_hw: bool,
    /// 主控端是否走硬件解码。
    pub decode_hw: bool,
}

/// 协商编解码:host 编码能力 ∩ controller 解码能力,按偏好选。
///
/// 默认偏好序(无用户指定时):硬 H264(延迟最低、WebRTC 原生、
/// 各平台硬编普遍)> 硬 AV1 > 硬 VP9 > 硬 VP8 > 软 VP9 > 软 VP8
/// > 软 AV1(仅性能门通过)。理由:远控第一优先级是延迟与 CPU
/// 占用,不是压缩率;AV1 软编压缩率最高但实时编码代价最大,
/// 只在硬编或实测达标时用。`preferred` 为用户在协助页选的
/// 编解码(画质/流畅预设映射),可行则优先于默认序。
/// `allow_non_webrtc` 为将来自研传输预留,默认 false 时 H265
/// 永不入选。无交集返回 None,调用方应降级为看屏截图模式并
/// 明示,而不是黑屏。
pub fn negotiate_codec(
    host: &[(VideoCodec, CodecSupport)],
    controller: &[(VideoCodec, CodecSupport)],
    preferred: Option<VideoCodec>,
    allow_non_webrtc: bool,
) -> Option<NegotiatedCodec> {
    encoder_chain(host, controller, preferred, allow_non_webrtc)
        .into_iter()
        .next()
}

/// 编码器回退链:与 [`negotiate_codec`] 同一偏好序,但返回全部
/// 可行项,供硬编不可用/运行期失败时逐级降级
/// (硬编 → 软 VP9 → 软 VP8 → 软 H264 → 软 AV1)。
///
/// 与旧协商口径的一处细化:同一 codec 的硬/软是链上两个独立
/// 条目(硬 VP9 在链中时软 VP9 仍保留),否则硬编运行期挂掉
/// 后无路可退。软条目要求 `encode_sw && sw_encode_perf_ok`
/// (性能门,见 [`SwPerfProbe`]),硬条目只要求 `encode_hw`;
/// 两者都要求主控可解码。`preferred` 可行时排链首,其余按
/// 默认序跟随(去重)。
pub fn encoder_chain(
    host: &[(VideoCodec, CodecSupport)],
    controller: &[(VideoCodec, CodecSupport)],
    preferred: Option<VideoCodec>,
    allow_non_webrtc: bool,
) -> Vec<NegotiatedCodec> {
    // (codec, 是否硬编条目) 偏好表。
    const ORDER: &[(VideoCodec, bool)] = &[
        (VideoCodec::H264, true),
        (VideoCodec::Av1, true),
        (VideoCodec::Vp9, true),
        (VideoCodec::Vp8, true),
        (VideoCodec::Vp9, false),
        (VideoCodec::Vp8, false),
        (VideoCodec::H264, false),
        (VideoCodec::Av1, false),
        (VideoCodec::H265, true),
        (VideoCodec::H265, false),
    ];
    let entry = |codec: VideoCodec, hw: bool| -> Option<NegotiatedCodec> {
        if !allow_non_webrtc && !codec.webrtc_ok() {
            return None;
        }
        let h = host.iter().find(|(c, _)| *c == codec)?.1;
        let c = controller.iter().find(|(c, _)| *c == codec)?.1;
        let encode_ok = if hw {
            h.encode_hw
        } else {
            h.encode_sw && h.sw_encode_perf_ok
        };
        if encode_ok && c.can_decode() {
            Some(NegotiatedCodec {
                codec,
                encode_hw: hw,
                decode_hw: c.decode_hw,
            })
        } else {
            None
        }
    };
    let mut chain: Vec<NegotiatedCodec> = Vec::new();
    let push = |n: NegotiatedCodec, chain: &mut Vec<NegotiatedCodec>| {
        if !chain
            .iter()
            .any(|x| x.codec == n.codec && x.encode_hw == n.encode_hw)
        {
            chain.push(n);
        }
    };
    if let Some(p) = preferred {
        // 用户指定优先:硬条目优先于同 codec 软条目。
        if let Some(n) = entry(p, true).or_else(|| entry(p, false)) {
            push(n, &mut chain);
        }
    }
    for &(codec, hw) in ORDER {
        if let Some(n) = entry(codec, hw) {
            push(n, &mut chain);
        }
    }
    chain
}

// ---------------------------------------------------------------------
// 硬编兜底软编:性能门 + 回退状态机
//
// 诚实标注(2026-12 核查 crates.io):没有成熟的纯 Rust VP8/VP9
// 编码器。`vpx-encode`(0.6.2)是 libvpx 的 FFI 封装(需打包
// C 库);`rav1e`(0.8.1)是纯 Rust AV1 编码器,但实时屏幕编码
// 代价高、且不是 VP8/VP9。所以软编只能是平台实现,经
// remote_pipeline::VideoEncoder trait 接入,本层只管策略:
//   - Windows:MediaFoundation 硬编;软编无系统 VPx,需打包 libvpx。
//   - macOS/iOS:VideoToolbox 只有 H264/HEVC 硬编,无 VP8/VP9
//     编解码(解码亦然);软编需打包 libvpx,否则回退链在该端
//     只剩硬 H264,失败即降级截图模式并明示。
//   - Android:MediaCodec 硬编 + c2.android.vp8/vp9 软件编码器
//     (系统自带,质量/速度因机型而异,性能门实测把关)。
//   - Linux:VAAPI/NVENC 硬编;软编 libvpx(发行版包或打包)。
// 平台层把"软编是否存在"填进 CodecSupport.encode_sw,把实测
// 性能门结果填进 sw_encode_perf_ok;两者缺一软条目不入链。
// ---------------------------------------------------------------------

/// 软编性能门判定:样本 p95 编码耗时须 ≤ 帧间隔的 70%
/// (留 30% 给采集/封装/网络与系统抖动)。样本不足 8 个
/// 判不通过——未测不启用,与 CodecSupport 约定一致。
pub fn sw_perf_gate_ok(samples_ms: &[u32], target_fps: u32) -> bool {
    if samples_ms.len() < 8 || target_fps == 0 {
        return false;
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_unstable();
    // p95:向上取整下标,小样本时偏保守。
    let idx = ((sorted.len() * 95).div_ceil(100)).min(sorted.len()) - 1;
    let p95 = sorted[idx] as u64;
    let interval_ms = 1000u64 / target_fps as u64;
    p95 * 10 <= interval_ms * 7
}

/// 软编性能探针:平台层在会话前/空闲时用目标分辨率真实编码
/// 若干帧(或运行期采样),喂耗时进来;`verdict` 缓存判定,
/// 结果填回 [`CodecSupport::sw_encode_perf_ok`]。分辨率或
/// 目标帧率变化后应新建探针重测,不能沿用旧结论。
#[derive(Debug, Clone)]
pub struct SwPerfProbe {
    target_fps: u32,
    samples_ms: Vec<u32>,
}

impl SwPerfProbe {
    pub fn new(target_fps: u32) -> Self {
        SwPerfProbe {
            target_fps,
            samples_ms: Vec::new(),
        }
    }
    pub fn record(&mut self, encode_ms: u32) {
        // 只留最近 64 个样本,避免长会话内存与旧数据污染。
        if self.samples_ms.len() >= 64 {
            self.samples_ms.remove(0);
        }
        self.samples_ms.push(encode_ms);
    }
    pub fn sample_count(&self) -> usize {
        self.samples_ms.len()
    }
    /// None = 样本不足未判定;Some(ok) = 性能门结论。
    pub fn verdict(&self) -> Option<bool> {
        if self.samples_ms.len() < 8 {
            None
        } else {
            Some(sw_perf_gate_ok(&self.samples_ms, self.target_fps))
        }
    }
    /// 把判定填进能力声明(未判定保持 false)。
    pub fn apply_to(&self, support: &mut CodecSupport) {
        support.sw_encode_perf_ok = self.verdict().unwrap_or(false);
    }
}

/// 回退触发原因(日志/上报用)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    /// 编码器创建/编码返回错误(硬编被占用、驱动崩溃等)。
    EncodeError,
    /// 连续编码耗时超帧间隔(CPU 跟不上,降级换更轻的)。
    PerfOverrun,
}

/// 编码器回退状态机:沿 [`encoder_chain`] 单向降级。
///
/// 规则:
/// - 硬编失败直接跳到链上第一个软条目(软 VP9 优先),不逐个
///   试其它硬编——硬编失败多为驱动/会话级问题,同机其它硬编
///   大概率同样不可用,逐个试只会延长黑屏;软编失败则逐级
///   下一软条目(VP9→VP8→H264→AV1)。
/// - 性能降级:连续 [`Self::OVERRUN_STREAK_LIMIT`] 帧编码耗时
///   超帧间隔才降,单帧抖动不降;降级后计数清零。
/// - 只降不升:会话内不自动回升(防抖动/反复重协商),新会话
///   或分辨率大变时调用方 `reset()` 重新从链首试。
/// - 每次切换后调用方必须强制关键帧并通知对端 codec 变更
///   (重协商或媒体信封 codec 字节变化),本状态机只给决策。
#[derive(Debug, Clone)]
pub struct EncoderFallback {
    chain: Vec<NegotiatedCodec>,
    idx: usize,
    overrun_streak: u32,
    switches: u32,
    last_reason: Option<FallbackReason>,
}

impl EncoderFallback {
    pub const OVERRUN_STREAK_LIMIT: u32 = 5;

    /// 链为空返回 None(无共同 codec,降级截图模式)。
    pub fn new(chain: Vec<NegotiatedCodec>) -> Option<Self> {
        if chain.is_empty() {
            return None;
        }
        Some(EncoderFallback {
            chain,
            idx: 0,
            overrun_streak: 0,
            switches: 0,
            last_reason: None,
        })
    }

    pub fn current(&self) -> NegotiatedCodec {
        self.chain[self.idx]
    }
    pub fn switches(&self) -> u32 {
        self.switches
    }
    pub fn last_reason(&self) -> Option<FallbackReason> {
        self.last_reason
    }
    /// 链上还剩几个可降级条目(不含当前)。
    pub fn remaining(&self) -> usize {
        self.chain.len() - self.idx - 1
    }

    fn advance(&mut self, reason: FallbackReason) -> Option<NegotiatedCodec> {
        let cur = self.current();
        let next_idx = if cur.encode_hw {
            // 硬编失败:跳过其余硬条目,直达第一个软条目。
            (self.idx + 1..self.chain.len()).find(|&i| !self.chain[i].encode_hw)
        } else if self.idx + 1 < self.chain.len() {
            Some(self.idx + 1)
        } else {
            None
        }?;
        self.idx = next_idx;
        self.overrun_streak = 0;
        self.switches += 1;
        self.last_reason = Some(reason);
        Some(self.current())
    }

    /// 当前编码器报错:降级并返回新条目;链尽返回 None
    /// (调用方降级截图模式并明示,不黑屏)。
    pub fn on_encode_error(&mut self) -> Option<NegotiatedCodec> {
        self.advance(FallbackReason::EncodeError)
    }

    /// 喂一帧编码耗时。连续超帧间隔达阈值时降级并返回
    /// 新条目,否则 None。`target_fps` 为当前 QoS 帧率。
    pub fn on_encode_sample(
        &mut self,
        encode_ms: u32,
        target_fps: u32,
    ) -> Option<NegotiatedCodec> {
        if target_fps == 0 {
            return None;
        }
        let interval_ms = 1000 / target_fps;
        if encode_ms <= interval_ms {
            self.overrun_streak = 0;
            return None;
        }
        self.overrun_streak += 1;
        if self.overrun_streak >= Self::OVERRUN_STREAK_LIMIT {
            self.advance(FallbackReason::PerfOverrun)
        } else {
            None
        }
    }

    /// 回到链首(新会话/分辨率大变后重探硬编)。
    pub fn reset(&mut self) {
        self.idx = 0;
        self.overrun_streak = 0;
        self.last_reason = None;
    }
}

// ---------------------------------------------------------------------
// 自适应 QoS(码率 / 帧率 / 分辨率缩放)
// ---------------------------------------------------------------------

/// QoS 输入采样(平台层每 500ms~1s 上报一次)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QosSample {
    /// 往返延迟 ms(WebRTC stats 或 KeepAlive 往返)。
    pub rtt_ms: u32,
    /// 丢包率千分比(0..=1000)。
    pub loss_permille: u32,
    /// 单帧编码耗时 ms(硬编通常 <5,软编高分辨率可达数十)。
    pub encode_ms: u32,
    /// 编码/发送队列积压帧数(>2 说明产出快于网络消费)。
    pub queued_frames: u32,
    /// 画面变化比例千分比(脏区面积/全屏;静态桌面接近 0)。
    pub changed_permille: u32,
}

/// QoS 输出策略(建议值,平台层应用到编码器/sender)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QosPolicy {
    pub bitrate_bps: u32,
    pub fps: u32,
    /// 分辨率缩放分母:1=原始,2=长宽各半。只在持续过载时升。
    pub scale_divisor: u32,
    /// 是否要求下一帧强制关键帧(分辨率/编解码切换后必须)。
    pub force_keyframe: bool,
}

/// 自适应控制器。设计要点(借鉴 RustDesk video_qos 的延迟梯度
/// 思想,参数按配对协助场景重调):
/// - 延迟梯度分三档:好(<150ms 且丢包<2%)缓慢上探,中
///   (150..250ms 或丢包 2%..5%)温和下调,差(>250ms 或丢包
///   >5% 或队列积压>3)快速下调并降帧;
/// - 静态画面(变化<1%)主动降到 5fps 与码率地板,省电省流量,
///   画面一动立即恢复(不等梯度);
/// - 编码耗时超过帧间隔说明 CPU 跟不上,先降帧再降分辨率,
///   与网络无关;
/// - 所有调整带冷却,避免码率抖动引起画质呼吸。
#[derive(Debug, Clone)]
pub struct VideoQos {
    codec: VideoCodec,
    width: u32,
    height: u32,
    max_fps: u32,
    bitrate_bps: u32,
    fps: u32,
    scale_divisor: u32,
    last_adjust_ms: i64,
    overload_streak: u32,
    was_static: bool,
}

/// 码率地板:再差也要能看清文字轮廓。
pub const QOS_MIN_BITRATE_BPS: u32 = 200_000;
/// 调整冷却:两次上探至少间隔这么久(下调不受限,保延迟优先)。
pub const QOS_PROBE_COOLDOWN_MS: i64 = 2_000;

impl VideoQos {
    pub fn new(codec: VideoCodec, width: u32, height: u32, max_fps: u32) -> Self {
        let max_fps = max_fps.clamp(5, 60);
        let ceiling = Self::ceiling_bps(codec, width, height, max_fps);
        VideoQos {
            codec,
            width,
            height,
            max_fps,
            // 起步取天花板一半:局域网直连很快上探满,中继弱网
            // 不至于开局就堵爆队列。
            bitrate_bps: (ceiling / 2).max(QOS_MIN_BITRATE_BPS),
            fps: max_fps,
            scale_divisor: 1,
            last_adjust_ms: i64::MIN / 2,
            overload_streak: 0,
            was_static: false,
        }
    }

    /// 码率天花板:按像素率与编解码效率粗算(约 0.1 bit/像素
    /// @H264 为文字桌面可接受上限),封顶 20Mbps 防中继流量失控。
    pub fn ceiling_bps(codec: VideoCodec, width: u32, height: u32, fps: u32) -> u32 {
        let pixels = width as u64 * height as u64;
        let base = pixels * fps as u64 / 10; // 0.1 bpp
        let scaled = base * 1000 / codec.efficiency_permille() as u64;
        scaled.clamp(QOS_MIN_BITRATE_BPS as u64, 20_000_000) as u32
    }

    pub fn policy(&self) -> QosPolicy {
        QosPolicy {
            bitrate_bps: self.bitrate_bps,
            fps: self.fps,
            scale_divisor: self.scale_divisor,
            force_keyframe: false,
        }
    }

    /// 喂一个采样,返回新策略。`now_ms` 由调用方注入(与
    /// remote.rs 同约定,便于确定性测试)。
    pub fn on_sample(&mut self, s: QosSample, now_ms: i64) -> QosPolicy {
        let mut force_keyframe = false;
        let ceiling = Self::ceiling_bps(
            self.codec,
            self.width / self.scale_divisor,
            self.height / self.scale_divisor,
            self.max_fps,
        );

        // 静态画面:降帧降码率,画面恢复活动时立即弹回。
        if s.changed_permille < 10 {
            self.was_static = true;
            self.fps = 5.min(self.max_fps);
            self.bitrate_bps = self.bitrate_bps.min(QOS_MIN_BITRATE_BPS * 2);
            return self.policy();
        }
        // 仅静态降帧后活动恢复时弹回;网络/CPU 降的帧率不靠
        // 画面活动恢复(否则过载降帧会被下一采样立刻撤销)。
        if self.was_static && s.rtt_ms < 250 {
            self.was_static = false;
            self.fps = self.max_fps;
        }

        // CPU 跟不上:编码耗时超过帧间隔的 80%。
        let frame_interval_ms = 1000 / self.fps.max(1);
        if s.encode_ms * 5 > frame_interval_ms * 4 {
            self.overload_streak += 1;
            if self.fps > 15 {
                self.fps = 15;
            } else if self.scale_divisor < 2 && self.overload_streak >= 3 {
                self.scale_divisor = 2;
                force_keyframe = true;
                self.overload_streak = 0;
            }
            self.bitrate_bps = self.bitrate_bps.min(ceiling);
            let mut p = self.policy();
            p.force_keyframe = force_keyframe;
            return p;
        }
        self.overload_streak = 0;

        let bad = s.rtt_ms > 250 || s.loss_permille > 50 || s.queued_frames > 3;
        let mid = s.rtt_ms >= 150 || s.loss_permille >= 20 || s.queued_frames > 1;
        if bad {
            // 快速下调:码率 ×0.7,帧率阶梯降(60→30→15)。
            self.bitrate_bps = (self.bitrate_bps * 7 / 10).max(QOS_MIN_BITRATE_BPS);
            self.fps = match self.fps {
                f if f > 30 => 30,
                f if f > 15 => 15,
                f => f,
            };
            self.last_adjust_ms = now_ms;
        } else if mid {
            self.bitrate_bps = (self.bitrate_bps * 17 / 20).max(QOS_MIN_BITRATE_BPS);
            self.last_adjust_ms = now_ms;
        } else if now_ms - self.last_adjust_ms >= QOS_PROBE_COOLDOWN_MS {
            // 网络好:缓慢上探 ×1.08,帧率恢复,分辨率缩放回收。
            self.bitrate_bps = (self.bitrate_bps * 108 / 100).min(ceiling);
            if self.scale_divisor > 1 && self.bitrate_bps >= ceiling {
                self.scale_divisor = 1;
                force_keyframe = true;
            }
            self.last_adjust_ms = now_ms;
        }
        let mut p = self.policy();
        p.force_keyframe = force_keyframe;
        p
    }
}

// ---------------------------------------------------------------------
// 剪贴板同步守卫(防回环 + 分格式授权)
// ---------------------------------------------------------------------

/// 剪贴板内容类别。文件剪贴板(复制文件本身)与文本/图片是
/// 不同权限:前者等价文件传输,必须单独授权。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardKind {
    Text,
    Html,
    Image,
    /// 文件列表(本体走 transfer,这里只同步清单标记)。
    Files,
}

impl ClipboardKind {
    pub fn from_format(f: ClipboardFormat) -> Self {
        match f {
            ClipboardFormat::Text => ClipboardKind::Text,
            ClipboardFormat::Html => ClipboardKind::Html,
            ClipboardFormat::Png => ClipboardKind::Image,
        }
    }
}

/// 剪贴板同步判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardVerdict {
    /// 应用到本地剪贴板。
    Apply,
    /// 是自己刚同步出去的内容被对端回传(回环),忽略。
    Echo,
    /// 与本地当前内容相同,无需应用。
    Duplicate,
    /// 权限不足(方向或文件类别未授权),丢弃并记日志。
    Denied,
    /// 超过大小上限,应改走 transfer 文件通道。
    TooLarge,
}

/// 防回环守卫:记录最近一次**本端发出**与**本端应用**的内容
/// 哈希。双向同步的经典坑:A 复制→同步到 B→B 的剪贴板监听
/// 触发→再同步回 A→A 监听触发……无守卫即无限回环且互相覆盖
/// 用户刚复制的新内容。哈希相同即判定回环/重复,不应用、
/// 不再转发。
#[derive(Debug, Default)]
pub struct ClipboardGuard {
    last_sent_hash: Option<[u8; 32]>,
    last_applied_hash: Option<[u8; 32]>,
    /// 会话建立时是否同步初始剪贴板。默认关:主控剪贴板里
    /// 可能有密码等敏感内容,不应在连上瞬间自动灌进被控端
    /// (RustDesk sync-init-clipboard 同理默认需显式开启)。
    pub sync_initial: bool,
}

impl ClipboardGuard {
    pub fn new(sync_initial: bool) -> Self {
        ClipboardGuard {
            last_sent_hash: None,
            last_applied_hash: None,
            sync_initial,
        }
    }

    fn hash(kind: ClipboardKind, data: &[u8]) -> [u8; 32] {
        // 域分隔:同字节不同类别不算同一内容。
        let mut buf = Vec::with_capacity(data.len() + 1);
        buf.push(kind as u8);
        buf.extend_from_slice(data);
        llcrypto::sha256(&buf)
    }

    /// 本端剪贴板变化、准备发出前调用:返回是否应发送。
    /// 若变化正是刚应用的对端内容触发的监听事件,返回 false。
    pub fn should_send(&mut self, kind: ClipboardKind, data: &[u8]) -> bool {
        let h = Self::hash(kind, data);
        if Some(h) == self.last_applied_hash {
            return false; // 应用对端内容引发的本地监听事件
        }
        if Some(h) == self.last_sent_hash {
            return false; // 同内容重复触发
        }
        self.last_sent_hash = Some(h);
        true
    }

    /// 收到对端剪贴板时判定。`granted` 为会话授予权限,
    /// `to_host` 表示方向是主控→被控(true)还是被控→主控。
    /// 文件类别额外要求 FILE_DROP 权限,与文本剪贴板权限
    /// 独立——只开文本同步时文件剪贴板必须被拒。
    pub fn on_receive(
        &mut self,
        kind: ClipboardKind,
        data: &[u8],
        granted: Permissions,
        to_host: bool,
    ) -> ClipboardVerdict {
        let dir_perm = if to_host {
            Permissions::CLIPBOARD_TO_HOST
        } else {
            Permissions::CLIPBOARD_TO_CONTROLLER
        };
        if !granted.contains(dir_perm) {
            return ClipboardVerdict::Denied;
        }
        if kind == ClipboardKind::Files && !granted.contains(Permissions::FILE_DROP) {
            return ClipboardVerdict::Denied;
        }
        if data.len() > MAX_CLIPBOARD_BYTES {
            return ClipboardVerdict::TooLarge;
        }
        let h = Self::hash(kind, data);
        if Some(h) == self.last_sent_hash {
            return ClipboardVerdict::Echo;
        }
        if Some(h) == self.last_applied_hash {
            return ClipboardVerdict::Duplicate;
        }
        self.last_applied_hash = Some(h);
        ClipboardVerdict::Apply
    }
}

// ---------------------------------------------------------------------
// 键盘模式
// ---------------------------------------------------------------------

/// 键盘翻译模式(借鉴 RustDesk Map/Translate 双模式思想,
/// 不做 Legacy 兼容模式——我们没有旧版本包袱)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardMode {
    /// 物理位置映射:发 HID usage,被控端按本地布局解释。
    /// 游戏/宏/特殊软件用;布局不同时字符会错位。
    Map,
    /// 字符翻译:发文本/keysym,被控端得到与主控所见相同的
    /// 字符。办公/中文输入默认;IME 上屏走 TextInput 事件。
    Translate,
}

impl KeyboardMode {
    /// 默认 Translate:协助场景以办公打字为主,所见即所得;
    /// 用户可在协助工具栏切 Map。
    pub fn default_for_assist() -> Self {
        KeyboardMode::Translate
    }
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
    fn negotiate_prefers_hw_h264_over_sw_vp9() {
        let host = [
            (VideoCodec::H264, sup(true, false, false, false, false)),
            (VideoCodec::Vp9, sup(false, true, false, false, true)),
        ];
        let ctrl = [
            (VideoCodec::H264, sup(false, false, true, true, false)),
            (VideoCodec::Vp9, sup(false, false, false, true, false)),
        ];
        let n = negotiate_codec(&host, &ctrl, None, false).unwrap();
        assert_eq!(n.codec, VideoCodec::H264);
        assert!(n.encode_hw && n.decode_hw);
    }

    #[test]
    fn negotiate_sw_av1_needs_perf_gate() {
        let host = [(VideoCodec::Av1, sup(false, true, false, false, false))];
        let ctrl = [(VideoCodec::Av1, sup(false, false, false, true, false))];
        assert!(negotiate_codec(&host, &ctrl, None, false).is_none());
        let host_ok = [(VideoCodec::Av1, sup(false, true, false, false, true))];
        assert_eq!(
            negotiate_codec(&host_ok, &ctrl, None, false).unwrap().codec,
            VideoCodec::Av1
        );
    }

    #[test]
    fn negotiate_h265_excluded_on_webrtc_and_preferred_respected() {
        let host = [
            (VideoCodec::H265, sup(true, false, false, false, false)),
            (VideoCodec::Vp8, sup(false, true, false, false, true)),
        ];
        let ctrl = [
            (VideoCodec::H265, sup(false, false, true, false, false)),
            (VideoCodec::Vp8, sup(false, false, false, true, false)),
        ];
        assert_eq!(
            negotiate_codec(&host, &ctrl, None, false).unwrap().codec,
            VideoCodec::Vp8
        );
        assert_eq!(
            negotiate_codec(&host, &ctrl, Some(VideoCodec::H265), true)
                .unwrap()
                .codec,
            VideoCodec::H265
        );
    }

    fn sample(rtt: u32, loss: u32, enc: u32, q: u32, changed: u32) -> QosSample {
        QosSample {
            rtt_ms: rtt,
            loss_permille: loss,
            encode_ms: enc,
            queued_frames: q,
            changed_permille: changed,
        }
    }

    #[test]
    fn qos_bad_network_cuts_bitrate_and_fps() {
        let mut q = VideoQos::new(VideoCodec::H264, 1920, 1080, 60);
        let start = q.policy();
        let p = q.on_sample(sample(400, 100, 3, 5, 500), 1_000);
        assert!(p.bitrate_bps < start.bitrate_bps);
        assert_eq!(p.fps, 30);
        let p2 = q.on_sample(sample(400, 100, 3, 5, 500), 2_000);
        assert_eq!(p2.fps, 15);
        assert!(p2.bitrate_bps >= QOS_MIN_BITRATE_BPS);
    }

    #[test]
    fn qos_good_network_probes_up_with_cooldown() {
        let mut q = VideoQos::new(VideoCodec::H264, 1920, 1080, 30);
        let start = q.policy().bitrate_bps;
        let p = q.on_sample(sample(30, 0, 3, 0, 500), 10_000);
        assert!(p.bitrate_bps > start);
        // 冷却内不上探。
        let p2 = q.on_sample(sample(30, 0, 3, 0, 500), 10_500);
        assert_eq!(p2.bitrate_bps, p.bitrate_bps);
    }

    #[test]
    fn qos_static_screen_drops_to_5fps_and_recovers() {
        let mut q = VideoQos::new(VideoCodec::H264, 1920, 1080, 30);
        let p = q.on_sample(sample(30, 0, 3, 0, 0), 1_000);
        assert_eq!(p.fps, 5);
        let p2 = q.on_sample(sample(30, 0, 3, 0, 800), 2_000);
        assert_eq!(p2.fps, 30);
    }

    #[test]
    fn qos_encode_overload_scales_down_resolution() {
        let mut q = VideoQos::new(VideoCodec::Vp9, 3840, 2160, 30);
        // 软编 4K 每帧 60ms >> 帧间隔。
        let mut p = q.policy();
        for i in 0..6 {
            p = q.on_sample(sample(30, 0, 60, 0, 500), i * 1_000);
        }
        assert_eq!(p.fps, 15);
        assert_eq!(p.scale_divisor, 2);
    }

    #[test]
    fn clipboard_echo_and_duplicate_suppressed() {
        let mut a = ClipboardGuard::new(false);
        let mut b = ClipboardGuard::new(false);
        let all = Permissions::all();
        assert!(a.should_send(ClipboardKind::Text, b"hello"));
        assert_eq!(
            b.on_receive(ClipboardKind::Text, b"hello", all, true),
            ClipboardVerdict::Apply
        );
        // B 应用后本地监听触发,不应回发。
        assert!(!b.should_send(ClipboardKind::Text, b"hello"));
        // 万一回传到 A,A 判定回环。
        assert_eq!(
            a.on_receive(ClipboardKind::Text, b"hello", all, false),
            ClipboardVerdict::Echo
        );
        // B 重复收到同内容。
        assert_eq!(
            b.on_receive(ClipboardKind::Text, b"hello", all, true),
            ClipboardVerdict::Duplicate
        );
        // 新内容正常走。
        assert!(b.should_send(ClipboardKind::Text, b"world"));
    }

    #[test]
    fn clipboard_files_need_separate_permission() {
        let mut g = ClipboardGuard::new(false);
        // 只开了文本方向权限,没开 FILE_DROP。
        let text_only = Permissions::CLIPBOARD_TO_HOST;
        assert_eq!(
            g.on_receive(ClipboardKind::Files, b"list", text_only, true),
            ClipboardVerdict::Denied
        );
        assert_eq!(
            g.on_receive(ClipboardKind::Text, b"hi", text_only, true),
            ClipboardVerdict::Apply
        );
        // 反方向未授权同样拒。
        assert_eq!(
            g.on_receive(ClipboardKind::Text, b"hi2", text_only, false),
            ClipboardVerdict::Denied
        );
    }
    #[test]
    fn encoder_chain_keeps_hw_and_sw_entries_and_order() {
        // 硬 H264 + 硬/软 VP9 + 软 VP8(性能门过);主控全可解。
        let host = [
            (VideoCodec::H264, sup(true, false, false, false, false)),
            (VideoCodec::Vp9, sup(true, true, false, false, true)),
            (VideoCodec::Vp8, sup(false, true, false, false, true)),
            // 软 AV1 性能门未过:不入链。
            (VideoCodec::Av1, sup(false, true, false, false, false)),
        ];
        let ctrl = [
            (VideoCodec::H264, sup(false, false, true, true, false)),
            (VideoCodec::Vp9, sup(false, false, false, true, false)),
            (VideoCodec::Vp8, sup(false, false, false, true, false)),
            (VideoCodec::Av1, sup(false, false, false, true, false)),
        ];
        let chain = encoder_chain(&host, &ctrl, None, false);
        let got: Vec<(VideoCodec, bool)> =
            chain.iter().map(|n| (n.codec, n.encode_hw)).collect();
        assert_eq!(
            got,
            vec![
                (VideoCodec::H264, true),
                (VideoCodec::Vp9, true),
                (VideoCodec::Vp9, false),
                (VideoCodec::Vp8, false),
            ]
        );
        // negotiate_codec 与链首一致。
        assert_eq!(negotiate_codec(&host, &ctrl, None, false), chain.first().copied());
        // preferred 排链首且不重复。
        let chain_p = encoder_chain(&host, &ctrl, Some(VideoCodec::Vp8), false);
        assert_eq!(chain_p[0].codec, VideoCodec::Vp8);
        assert_eq!(chain_p.len(), chain.len());
    }

    #[test]
    fn fallback_hw_failure_jumps_to_sw_vp9_then_vp8() {
        let host = [
            (VideoCodec::H264, sup(true, false, false, false, false)),
            (VideoCodec::Av1, sup(true, false, false, false, false)),
            (VideoCodec::Vp9, sup(false, true, false, false, true)),
            (VideoCodec::Vp8, sup(false, true, false, false, true)),
        ];
        let ctrl = [
            (VideoCodec::H264, sup(false, false, true, true, false)),
            (VideoCodec::Av1, sup(false, false, true, true, false)),
            (VideoCodec::Vp9, sup(false, false, false, true, false)),
            (VideoCodec::Vp8, sup(false, false, false, true, false)),
        ];
        let mut fb = EncoderFallback::new(encoder_chain(&host, &ctrl, None, false)).unwrap();
        assert_eq!(fb.current().codec, VideoCodec::H264);
        // 硬编失败:跳过硬 AV1,直达软 VP9。
        let n = fb.on_encode_error().unwrap();
        assert_eq!((n.codec, n.encode_hw), (VideoCodec::Vp9, false));
        assert_eq!(fb.last_reason(), Some(FallbackReason::EncodeError));
        // 软 VP9 再失败:软 VP8;再失败链尽。
        assert_eq!(fb.on_encode_error().unwrap().codec, VideoCodec::Vp8);
        assert!(fb.on_encode_error().is_none());
        assert_eq!(fb.switches(), 2);
        // reset 回链首重探硬编。
        fb.reset();
        assert_eq!(fb.current().codec, VideoCodec::H264);
    }

    #[test]
    fn fallback_perf_overrun_needs_streak() {
        let host = [
            (VideoCodec::Vp9, sup(false, true, false, false, true)),
            (VideoCodec::Vp8, sup(false, true, false, false, true)),
        ];
        let ctrl = [
            (VideoCodec::Vp9, sup(false, false, false, true, false)),
            (VideoCodec::Vp8, sup(false, false, false, true, false)),
        ];
        let mut fb = EncoderFallback::new(encoder_chain(&host, &ctrl, None, false)).unwrap();
        // 30fps 帧间隔 33ms:偶发超限不降,连续 5 帧超限降 VP8。
        for _ in 0..4 {
            assert!(fb.on_encode_sample(50, 30).is_none());
        }
        assert!(fb.on_encode_sample(10, 30).is_none()); // 恢复清零
        for _ in 0..4 {
            assert!(fb.on_encode_sample(50, 30).is_none());
        }
        let n = fb.on_encode_sample(50, 30).unwrap();
        assert_eq!(n.codec, VideoCodec::Vp8);
        assert_eq!(fb.last_reason(), Some(FallbackReason::PerfOverrun));
    }

    #[test]
    fn sw_perf_gate_probe() {
        // 样本不足:未判定,填回保持 false。
        let mut probe = SwPerfProbe::new(30);
        let mut support = sup(false, true, false, false, false);
        probe.record(5);
        assert_eq!(probe.verdict(), None);
        probe.apply_to(&mut support);
        assert!(!support.sw_encode_perf_ok);
        // 30fps 间隔 33ms,70% = 23ms:p95 20ms 过,40ms 不过。
        assert!(sw_perf_gate_ok(&[20; 16], 30));
        assert!(!sw_perf_gate_ok(&[40; 16], 30));
        assert!(!sw_perf_gate_ok(&[1; 4], 30));
        for _ in 0..15 {
            probe.record(20);
        }
        assert_eq!(probe.verdict(), Some(true));
        probe.apply_to(&mut support);
        assert!(support.sw_encode_perf_ok);
    }
}
