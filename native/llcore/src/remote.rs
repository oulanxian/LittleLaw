//! remote 远控信令/授权状态机(sans-IO)。
//!
//! 对应方案 §5:仅已配对设备可申请、每次会话单独授权(弹窗显示
//! 申请方设备名/指纹安全码)、被控端常驻指示 + 一键断开、注入事件
//! 全量日志、键鼠走 DataChannel(坐标归一化、多显示器)、iOS 被控
//! 只能看屏指导([`Capability::ViewOnly`])。媒体管线与真实注入在
//! 平台层,本模块只管信令消息、授权状态机与输入事件的校验/节流。
//!
//! 形态与 pairing 一致:sans-IO,不持有 socket/DataChannel。传输层
//! 把收到的字节 [`RemoteMessage::decode`] 后连同**传输层认证过的
//! 对端指纹**交给 [`RemoteHost::on_message`] /
//! [`RemoteController::on_message`],模块返回要发回的消息与要通知
//! UI/注入层的事件。时钟由调用方注入(`now_ms`,Unix 毫秒),过期
//! 判定不读系统时间,便于确定性测试。
//!
//! # 信任模型(安全语义,接入层必须遵守)
//!
//! - 申请方身份以传输层认证指纹为准(TLS 指纹 pinning / 已签名
//!   信封),**不信任消息内自报指纹**:`on_message` 的
//!   `authenticated_fingerprint` 必须来自已认证通道;消息内
//!   `controller_fingerprint` 与之不一致即拒绝
//!   ([`RejectReason::FingerprintMismatch`])。自报的设备名仅作
//!   展示,弹窗同时显示指纹短码与 [`safety_code`],用户核对的
//!   信任锚是配对时已确认的指纹,不是名字。
//! - 仅已配对指纹可申请([`PairedPeers`]);未配对直接拒绝并记
//!   日志,不进待授权队列、不弹窗(防骚扰)。
//! - 每次会话单独授权:交互模式必须被控用户显式
//!   [`RemoteHost::accept`];授权只对该 `session_id` 有效,会话
//!   结束即失效,无"记住授权"。用户拒绝后同一设备有
//!   [`REJECT_COOLDOWN_MS`] 冷却,防弹窗轰炸。
//! - 无人值守是唯一免弹窗路径,前提是被控端预先开启并设独立
//!   密码;密码不走线:主控发绑定 `request_id`/双方指纹/时间戳
//!   的证明哈希(见 [`password_proof`]),被控端常量时间比对,
//!   证明有新鲜度窗口 + 已用 `request_id` 防重放,连续失败锁定
//!   ([`PASSWORD_MAX_FAILURES`] / [`PASSWORD_LOCKOUT_MS`])。
//!   注意被控端存的校验值对本协议是密码等价物(拿到即可伪造
//!   证明),须存受保护存储;它不能反推出密码明文,也不能用于
//!   其他协议(域分隔)。远控通道本身仍须端到端加密,本模块不
//!   替代传输加密。
//! - 能力协商只降不升:授予能力 = min(申请, 被控平台能力,
//!   无人值守上限),权限 = 申请 ∩ 被控策略。被控侧对每条输入
//!   事件按授予能力/权限再校验一遍:ViewOnly 会话收到键鼠注入
//!   一律丢弃并记日志(iOS 看屏指导只放行标注指针),不依赖
//!   主控自觉。主控侧同样校验授予不超过申请,超授视为协议
//!   错误并终止。
//! - 会话中任一端可断开;被控端一键断开
//!   ([`RemoteHost::end_session`])、取消配对
//!   ([`RemoteHost::on_peer_unpaired`])、全局熔断
//!   ([`RemoteHost::revoke_all`])都立即终止会话并通知对端。
//!   会话期间 [`RemoteHost::indicator`] 恒为 `Some`,UI 必须常驻
//!   显示;订阅晚到的 UI 用 [`RemoteHost::pending_request`] /
//!   [`RemoteHost::indicator`] 回放,不丢待授权申请(配对弹窗
//!   bug 的教训)。
//! - 注入事件全量记日志([`MemoryLog`],可导出/排空落盘)。
//!   日志不记剪贴板与文本输入的内容(只记字节数),但记按键码,
//!   日志文件本身按敏感数据保管。
//!
//! # 线格式(自有二进制,版本 1)
//!
//! 帧:`[version u8=1][kind u8][payload_len u32 LE][payload]`。
//! payload 内整数全小端;字符串 `u16 长度 + UTF-8`;字节串
//! `u32 长度 + 原始字节`;布尔单字节 0/1;坐标为归一化定点
//! `u32`,取值 `0..=1_000_000`(见 [`norm_to_micro`]),按
//! `display_id` 选显示器。解码严格校验:版本/种类/长度精确
//! 匹配、payload 必须恰好消费完、枚举判别值已知、保留位为 0、
//! 各字段长度/区间上限,任一不符报 [`Error::Format`],不做
//! 容错猜测。编码侧同样先校验,非法消息不产出字节。
//!
//! 种类:1=Request、2=Accept、3=Reject、4=End、5=Input、
//! 6=KeepAlive。控制类(Request/Accept/Reject/End)与可靠输入
//! (按键/按钮/文本/剪贴板/拖拽标记)应走可靠有序通道;鼠标
//! 移动/滚轮/标注可走不可靠通道,被控侧按序号丢弃过期包。
//! KeepAlive 只证明对端存活,不刷新空闲计时(空闲指无输入)。
//!
//! 本模块只依赖 [`crate::error`] 与 llcrypto(SHA-256/随机数),
//! 不依赖 store/pairing:配对关系经 [`PairedPeers`] 注入,日志
//! 落盘经 [`MemoryLog::drain`] / 镜像回调交给调用方。状态机
//! 非 `Sync`,由引擎单线程持有或外部加锁。

use std::collections::{HashMap, HashSet, VecDeque};

use crate::error::{Error, Result};

/// 线格式版本。
pub const WIRE_VERSION: u8 = 1;
/// 申请等待授权超时(被控弹窗与主控等待同值)。
pub const REQUEST_TIMEOUT_MS: i64 = 60_000;
/// 单帧 payload 上限。
pub const MAX_PAYLOAD: usize = 1 << 20;
/// 剪贴板单条上限(更大走 transfer 文件通道)。
pub const MAX_CLIPBOARD_BYTES: usize = 512 * 1024;
/// 文本输入(IME 上屏)单条上限。
pub const MAX_TEXT_BYTES: usize = 4096;
/// 设备名上限(字节)。
pub const MAX_NAME_BYTES: usize = 128;
/// 申请理由/拒绝/结束说明上限(字节)。
pub const MAX_REASON_BYTES: usize = 256;
/// Accept 携带的显示器数上限。
pub const MAX_DISPLAYS: usize = 16;
/// 归一化坐标定点最大值(1.0)。
pub const NORM_MAX: u32 = 1_000_000;
/// 无人值守密码最小长度(字节)。
pub const PASSWORD_MIN_BYTES: usize = 8;
/// 无人值守密码连续失败锁定阈值。
pub const PASSWORD_MAX_FAILURES: u32 = 5;
/// 无人值守密码锁定时长。
pub const PASSWORD_LOCKOUT_MS: i64 = 5 * 60_000;
/// 无人值守证明新鲜度窗口(|now - created_ms| 上限)。
pub const UNATTENDED_FRESHNESS_MS: i64 = 120_000;
/// 用户拒绝后同一设备再次申请的冷却(防弹窗轰炸)。
pub const REJECT_COOLDOWN_MS: i64 = 30_000;
/// 主控鼠标移动默认合并/节流间隔。
pub const DEFAULT_MOVE_FLUSH_MS: i64 = 16;
/// 主控 KeepAlive 间隔。
pub const KEEPALIVE_INTERVAL_MS: i64 = 15_000;
/// 内存日志默认条数上限(超出丢最旧并计数)。
pub const DEFAULT_LOG_CAP: usize = 100_000;

/// 归一化坐标 f32(0.0..=1.0)→ 定点。越界/非有限报 Arg。
pub fn norm_to_micro(v: f32) -> Result<u32> {
    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return Err(Error::Arg("normalized coordinate out of range"));
    }
    Ok((v * NORM_MAX as f32).round() as u32)
}

/// 定点坐标 → 归一化 f32。入参须已校验 `<= NORM_MAX`。
pub fn micro_to_norm(v: u32) -> f32 {
    v.min(NORM_MAX) as f32 / NORM_MAX as f32
}

/// 指纹格式:64 位小写 hex(SHA-256(cert DER),与 identity 一致)。
pub fn is_valid_fingerprint(fp: &str) -> bool {
    fp.len() == 64
        && fp.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_fingerprint(fp: &str) -> Result<()> {
    if is_valid_fingerprint(fp) {
        Ok(())
    } else {
        Err(Error::Arg("invalid fingerprint"))
    }
}

/// 指纹短码(弹窗展示):前 16 位 hex,4 位一组。
pub fn short_fingerprint(fp: &str) -> String {
    let head: String = fp.chars().take(16).collect();
    let mut out = String::new();
    for (i, c) in head.chars().enumerate() {
        if i > 0 && i % 4 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// 双指纹安全码:排序后 SHA-256 域分隔哈希取 6 位数字。
/// 仅作弹窗人工核对的展示辅助,信任锚仍是配对指纹本身;
/// 与 identity 的 SAS 相互独立(本模块不依赖 identity)。
pub fn safety_code(fp_a: &str, fp_b: &str) -> String {
    let (lo, hi) = if fp_a <= fp_b {
        (fp_a, fp_b)
    } else {
        (fp_b, fp_a)
    };
    let digest = llcrypto::sha256(format!("littlelaw-remote-sas-v1:{lo}:{hi}").as_bytes());
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{n:06}")
}

/// 平台被控能力。排序即强弱:ViewOnly < Accessibility < FullControl,
/// 协商取 min 实现降级(iOS 被控恒 ViewOnly,Android 无障碍为
/// Accessibility,桌面真控制为 FullControl)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// 只能看屏 + 标注指导,禁止键鼠注入。
    ViewOnly = 0,
    /// 无障碍注入(点/滑/按键),无系统级真控制。
    Accessibility = 1,
    /// 真控制(SendInput/CGEvent/XTest 等)。
    FullControl = 2,
}

impl Capability {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Capability::ViewOnly),
            1 => Ok(Capability::Accessibility),
            2 => Ok(Capability::FullControl),
            _ => Err(Error::Format("unknown capability")),
        }
    }

    /// 是否允许键鼠注入。
    pub fn allows_input(self) -> bool {
        self != Capability::ViewOnly
    }
}

/// 会话权限位(与能力正交,协商取交集)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Permissions(u8);

impl Permissions {
    pub const NONE: Permissions = Permissions(0);
    /// 主控可把剪贴板写入被控端。
    pub const CLIPBOARD_TO_HOST: Permissions = Permissions(0b0001);
    /// 被控端可把剪贴板回传主控。
    pub const CLIPBOARD_TO_CONTROLLER: Permissions = Permissions(0b0010);
    /// 文件拖拽标记(文件本体走 transfer)。
    pub const FILE_DROP: Permissions = Permissions(0b0100);
    /// 标注指针(ViewOnly 看屏指导的核心权限)。
    pub const ANNOTATE: Permissions = Permissions(0b1000);

    const MASK: u8 = 0b1111;

    pub fn all() -> Permissions {
        Permissions(Self::MASK)
    }

    pub fn bits(self) -> u8 {
        self.0
    }

    /// 严格构造:保留位非 0 报 Format(线格式校验)。
    pub fn from_bits(bits: u8) -> Result<Permissions> {
        if bits & !Self::MASK != 0 {
            return Err(Error::Format("reserved permission bits set"));
        }
        Ok(Permissions(bits))
    }

    pub fn contains(self, other: Permissions) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn is_subset_of(self, other: Permissions) -> bool {
        other.contains(self)
    }

    pub fn intersect(self, other: Permissions) -> Permissions {
        Permissions(self.0 & other.0)
    }
}

impl std::ops::BitOr for Permissions {
    type Output = Permissions;
    fn bitor(self, rhs: Permissions) -> Permissions {
        Permissions(self.0 | rhs.0)
    }
}

/// 显示器描述(Accept 携带,主控据此做坐标映射)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    pub id: u16,
    pub width_px: u32,
    pub height_px: u32,
    /// 缩放千分比(1000 = 1.0)。
    pub scale_milli: u32,
    pub primary: bool,
}

impl DisplayInfo {
    fn validate(&self) -> Result<()> {
        if self.width_px == 0 || self.width_px > 65_535
            || self.height_px == 0 || self.height_px > 65_535
            || self.scale_milli == 0 || self.scale_milli > 8_000
        {
            return Err(Error::Arg("invalid display info"));
        }
        Ok(())
    }
}

/// 申请模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestMode {
    /// 弹窗等被控用户逐次授权。
    Interactive = 0,
    /// 无人值守:预授权 + 独立密码证明,免弹窗。
    Unattended = 1,
}

impl RequestMode {
    fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(RequestMode::Interactive),
            1 => Ok(RequestMode::Unattended),
            _ => Err(Error::Format("unknown request mode")),
        }
    }
}

/// 拒绝原因(线上传输,主控据此给用户明确提示)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    NotPaired = 0,
    FingerprintMismatch = 1,
    Busy = 2,
    UserRejected = 3,
    Timeout = 4,
    CapabilityUnavailable = 5,
    UnattendedDisabled = 6,
    PasswordRequired = 7,
    PasswordIncorrect = 8,
    RateLimited = 9,
    ProtocolError = 10,
}

impl RejectReason {
    fn from_u8(v: u8) -> Result<Self> {
        Ok(match v {
            0 => RejectReason::NotPaired,
            1 => RejectReason::FingerprintMismatch,
            2 => RejectReason::Busy,
            3 => RejectReason::UserRejected,
            4 => RejectReason::Timeout,
            5 => RejectReason::CapabilityUnavailable,
            6 => RejectReason::UnattendedDisabled,
            7 => RejectReason::PasswordRequired,
            8 => RejectReason::PasswordIncorrect,
            9 => RejectReason::RateLimited,
            10 => RejectReason::ProtocolError,
            _ => return Err(Error::Format("unknown reject reason")),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            RejectReason::NotPaired => "not_paired",
            RejectReason::FingerprintMismatch => "fingerprint_mismatch",
            RejectReason::Busy => "busy",
            RejectReason::UserRejected => "user_rejected",
            RejectReason::Timeout => "timeout",
            RejectReason::CapabilityUnavailable => "capability_unavailable",
            RejectReason::UnattendedDisabled => "unattended_disabled",
            RejectReason::PasswordRequired => "password_required",
            RejectReason::PasswordIncorrect => "password_incorrect",
            RejectReason::RateLimited => "rate_limited",
            RejectReason::ProtocolError => "protocol_error",
        }
    }
}

/// 会话结束原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// 本端用户主动断开(含取消待授权申请)。
    UserEnded = 0,
    /// 对端主动断开(收到 End 时本地记录用,线上一般不发)。
    PeerEnded = 1,
    IdleTimeout = 2,
    ConnectionLost = 3,
    /// 取消配对/熔断撤销。
    Revoked = 4,
    ProtocolError = 5,
}

impl EndReason {
    fn from_u8(v: u8) -> Result<Self> {
        Ok(match v {
            0 => EndReason::UserEnded,
            1 => EndReason::PeerEnded,
            2 => EndReason::IdleTimeout,
            3 => EndReason::ConnectionLost,
            4 => EndReason::Revoked,
            5 => EndReason::ProtocolError,
            _ => return Err(Error::Format("unknown end reason")),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::UserEnded => "user_ended",
            EndReason::PeerEnded => "peer_ended",
            EndReason::IdleTimeout => "idle_timeout",
            EndReason::ConnectionLost => "connection_lost",
            EndReason::Revoked => "revoked",
            EndReason::ProtocolError => "protocol_error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left = 0,
    Right = 1,
    Middle = 2,
    Back = 3,
    Forward = 4,
}

impl MouseButton {
    fn from_u8(v: u8) -> Result<Self> {
        Ok(match v {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            3 => MouseButton::Back,
            4 => MouseButton::Forward,
            _ => return Err(Error::Format("unknown mouse button")),
        })
    }
}

/// 键盘修饰键位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Modifiers(u16);

impl Modifiers {
    pub const NONE: Modifiers = Modifiers(0);
    pub const SHIFT: Modifiers = Modifiers(1 << 0);
    pub const CTRL: Modifiers = Modifiers(1 << 1);
    pub const ALT: Modifiers = Modifiers(1 << 2);
    pub const META: Modifiers = Modifiers(1 << 3);
    pub const CAPS_LOCK: Modifiers = Modifiers(1 << 4);
    pub const NUM_LOCK: Modifiers = Modifiers(1 << 5);
    const MASK: u16 = 0b11_1111;

    pub fn bits(self) -> u16 {
        self.0
    }

    pub fn from_bits(bits: u16) -> Result<Modifiers> {
        if bits & !Self::MASK != 0 {
            return Err(Error::Format("reserved modifier bits set"));
        }
        Ok(Modifiers(bits))
    }

    pub fn contains(self, other: Modifiers) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Modifiers {
    type Output = Modifiers;
    fn bitor(self, rhs: Modifiers) -> Modifiers {
        Modifiers(self.0 | rhs.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardFormat {
    Text = 0,
    Html = 1,
    Png = 2,
}

impl ClipboardFormat {
    fn from_u8(v: u8) -> Result<Self> {
        Ok(match v {
            0 => ClipboardFormat::Text,
            1 => ClipboardFormat::Html,
            2 => ClipboardFormat::Png,
            _ => return Err(Error::Format("unknown clipboard format")),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ClipboardFormat::Text => "text",
            ClipboardFormat::Html => "html",
            ClipboardFormat::Png => "png",
        }
    }
}

/// 文件拖拽阶段(标记事件,文件本体走 transfer 通道)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragPhase {
    Enter = 0,
    Over = 1,
    Drop = 2,
    Leave = 3,
}

impl DragPhase {
    fn from_u8(v: u8) -> Result<Self> {
        Ok(match v {
            0 => DragPhase::Enter,
            1 => DragPhase::Over,
            2 => DragPhase::Drop,
            3 => DragPhase::Leave,
            _ => return Err(Error::Format("unknown drag phase")),
        })
    }
}

/// 标注种类(ViewOnly 看屏指导:激光指针/画线)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationKind {
    Pointer = 0,
    DrawStart = 1,
    DrawPoint = 2,
    DrawEnd = 3,
    Clear = 4,
}

impl AnnotationKind {
    fn from_u8(v: u8) -> Result<Self> {
        Ok(match v {
            0 => AnnotationKind::Pointer,
            1 => AnnotationKind::DrawStart,
            2 => AnnotationKind::DrawPoint,
            3 => AnnotationKind::DrawEnd,
            4 => AnnotationKind::Clear,
            _ => return Err(Error::Format("unknown annotation kind")),
        })
    }
}

/// 输入事件。坐标均为目标显示器内归一化定点(0..=[`NORM_MAX`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    MouseMove {
        display_id: u16,
        x: u32,
        y: u32,
    },
    MouseButton {
        display_id: u16,
        x: u32,
        y: u32,
        button: MouseButton,
        pressed: bool,
        /// 连击数 1..=3(释放事件可为 0)。
        click_count: u8,
    },
    /// 滚轮增量:千分之一行(正 = 向下/向右),平台层换算。
    Wheel {
        display_id: u16,
        x: u32,
        y: u32,
        delta_x_milli: i32,
        delta_y_milli: i32,
    },
    /// 物理键:`code = (USB HID usage page << 16) | usage id`,
    /// 键盘页 0x07。布局无关,平台层映射到本地键码。
    Key {
        code: u32,
        pressed: bool,
        modifiers: Modifiers,
    },
    /// 文本上屏(IME/粘贴式注入),内容不进日志。
    TextInput { text: String },
    /// 剪贴板同步(方向由发送方决定,权限位分别把关)。
    Clipboard {
        format: ClipboardFormat,
        data: Vec<u8>,
    },
    /// 文件拖拽标记:只报位置/文件数/总字节,本体走 transfer。
    FileDrag {
        phase: DragPhase,
        display_id: u16,
        x: u32,
        y: u32,
        file_count: u16,
        total_bytes: u64,
    },
    /// 标注指针/画线(ViewOnly 亦可,需 ANNOTATE 权限)。
    Annotation {
        kind: AnnotationKind,
        display_id: u16,
        x: u32,
        y: u32,
        color_rgba: u32,
    },
}

impl InputEvent {
    /// 是否为可丢弃过期的指针类事件(移动/滚轮/标注),
    /// 可走不可靠通道;其余为可靠类,必须有序不丢。
    pub fn is_pointer_class(&self) -> bool {
        matches!(
            self,
            InputEvent::MouseMove { .. }
                | InputEvent::Wheel { .. }
                | InputEvent::Annotation { .. }
        )
    }

    /// 是否需要注入能力(ViewOnly 禁止)。标注/剪贴板由权限位
    /// 单独把关,不算键鼠注入。
    pub fn requires_input_capability(&self) -> bool {
        matches!(
            self,
            InputEvent::MouseMove { .. }
                | InputEvent::MouseButton { .. }
                | InputEvent::Wheel { .. }
                | InputEvent::Key { .. }
                | InputEvent::TextInput { .. }
                | InputEvent::FileDrag { .. }
        )
    }

    /// 所需权限位(主控→被控方向);None 表示仅能力把关。
    pub fn required_permission(&self) -> Option<Permissions> {
        match self {
            InputEvent::Clipboard { .. } => Some(Permissions::CLIPBOARD_TO_HOST),
            InputEvent::FileDrag { .. } => Some(Permissions::FILE_DROP),
            InputEvent::Annotation { .. } => Some(Permissions::ANNOTATE),
            _ => None,
        }
    }

    pub fn display_id(&self) -> Option<u16> {
        match self {
            InputEvent::MouseMove { display_id, .. }
            | InputEvent::MouseButton { display_id, .. }
            | InputEvent::Wheel { display_id, .. }
            | InputEvent::FileDrag { display_id, .. }
            | InputEvent::Annotation { display_id, .. } => Some(*display_id),
            _ => None,
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            InputEvent::MouseMove { .. } => "mouse_move",
            InputEvent::MouseButton { .. } => "mouse_button",
            InputEvent::Wheel { .. } => "wheel",
            InputEvent::Key { .. } => "key",
            InputEvent::TextInput { .. } => "text_input",
            InputEvent::Clipboard { .. } => "clipboard",
            InputEvent::FileDrag { .. } => "file_drag",
            InputEvent::Annotation { .. } => "annotation",
        }
    }

    /// 日志摘要:不含剪贴板/文本内容(只记字节数)。
    pub fn log_summary(&self) -> String {
        match self {
            InputEvent::MouseMove { display_id, x, y } => {
                format!("mouse_move d{display_id} ({x},{y})")
            }
            InputEvent::MouseButton {
                display_id,
                x,
                y,
                button,
                pressed,
                click_count,
            } => format!(
                "mouse_button d{display_id} ({x},{y}) {button:?} {} x{click_count}",
                if *pressed { "down" } else { "up" }
            ),
            InputEvent::Wheel {
                display_id,
                delta_x_milli,
                delta_y_milli,
                ..
            } => format!("wheel d{display_id} ({delta_x_milli},{delta_y_milli})"),
            InputEvent::Key {
                code,
                pressed,
                modifiers,
            } => format!(
                "key {code:#x} {} mods={:#x}",
                if *pressed { "down" } else { "up" },
                modifiers.bits()
            ),
            InputEvent::TextInput { text } => format!("text_input {}B", text.len()),
            InputEvent::Clipboard { format, data } => {
                format!("clipboard {} {}B", format.as_str(), data.len())
            }
            InputEvent::FileDrag {
                phase,
                display_id,
                file_count,
                total_bytes,
                ..
            } => format!("file_drag {phase:?} d{display_id} {file_count} files {total_bytes}B"),
            InputEvent::Annotation {
                kind,
                display_id,
                x,
                y,
                ..
            } => format!("annotation {kind:?} d{display_id} ({x},{y})"),
        }
    }

    fn validate(&self) -> Result<()> {
        let coord = |v: u32| -> Result<()> {
            if v > NORM_MAX {
                Err(Error::Arg("coordinate out of range"))
            } else {
                Ok(())
            }
        };
        match self {
            InputEvent::MouseMove { x, y, .. } => {
                coord(*x)?;
                coord(*y)
            }
            InputEvent::MouseButton {
                x,
                y,
                pressed,
                click_count,
                ..
            } => {
                coord(*x)?;
                coord(*y)?;
                if *click_count > 3 || (*pressed && *click_count == 0) {
                    return Err(Error::Arg("invalid click count"));
                }
                Ok(())
            }
            InputEvent::Wheel {
                x,
                y,
                delta_x_milli,
                delta_y_milli,
                ..
            } => {
                coord(*x)?;
                coord(*y)?;
                if (*delta_x_milli == 0 && *delta_y_milli == 0)
                    || delta_x_milli.abs() > 100_000
                    || delta_y_milli.abs() > 100_000
                {
                    return Err(Error::Arg("invalid wheel delta"));
                }
                Ok(())
            }
            InputEvent::Key { code, .. } => {
                if *code == 0 {
                    Err(Error::Arg("invalid key code"))
                } else {
                    Ok(())
                }
            }
            InputEvent::TextInput { text } => {
                if text.is_empty() || text.len() > MAX_TEXT_BYTES || text.contains('\0') {
                    return Err(Error::Arg("invalid text input"));
                }
                Ok(())
            }
            InputEvent::Clipboard { format, data } => {
                if data.is_empty() || data.len() > MAX_CLIPBOARD_BYTES {
                    return Err(Error::Arg("invalid clipboard size"));
                }
                if *format == ClipboardFormat::Text && std::str::from_utf8(data).is_err() {
                    return Err(Error::Arg("clipboard text not utf-8"));
                }
                Ok(())
            }
            InputEvent::FileDrag {
                phase,
                x,
                y,
                file_count,
                ..
            } => {
                coord(*x)?;
                coord(*y)?;
                if *phase != DragPhase::Leave && *file_count == 0 {
                    return Err(Error::Arg("drag without files"));
                }
                Ok(())
            }
            InputEvent::Annotation { x, y, .. } => {
                coord(*x)?;
                coord(*y)
            }
        }
    }
}

/// 远控申请(主控 → 被控)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRequest {
    /// 主控生成的非零随机 id,关联 Accept/Reject 与防重放。
    pub request_id: u64,
    /// 自报指纹,必须与传输层认证指纹一致(见模块信任模型)。
    pub controller_fingerprint: String,
    /// 自报设备名,仅展示。
    pub controller_name: String,
    pub requested_capability: Capability,
    /// false = 授予低于申请时直接拒绝,不降级。
    pub allow_downgrade: bool,
    pub requested_permissions: Permissions,
    pub mode: RequestMode,
    /// 无人值守密码证明(见 [`password_proof`]);
    /// 交互模式必须为 None,携带证明的交互申请按协议错误拒绝
    /// (避免无谓暴露证明)。
    pub password_proof: Option<[u8; 32]>,
    /// 主控创建时间(Unix 毫秒),无人值守新鲜度校验用。
    pub created_ms: i64,
    /// 申请理由(展示给被控用户,可空)。
    pub reason: String,
}

/// 授权接受(被控 → 主控)。session_id 由被控端签发。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAccept {
    pub request_id: u64,
    pub session_id: u64,
    pub host_fingerprint: String,
    pub host_name: String,
    pub granted_capability: Capability,
    pub granted_permissions: Permissions,
    /// 显示器表(Accept 下发);非空时输入 display_id 必须在表内,
    /// 空表表示平台未声明,被控侧不校验 display_id。
    pub displays: Vec<DisplayInfo>,
    /// 会话空闲超时毫秒,0 = 不限。
    pub idle_timeout_ms: u32,
}

/// 授权拒绝(被控 → 主控)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteReject {
    pub request_id: u64,
    pub reason: RejectReason,
    pub message: String,
}

/// 会话结束/申请取消(双向)。
/// `session_id = 0` 表示取消尚待授权的申请(以 request_id 关联);
/// 会话中结束时 request_id 填 0。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEnd {
    pub session_id: u64,
    pub request_id: u64,
    pub reason: EndReason,
    pub message: String,
}

/// 输入事件信封。seq 在会话内单调递增(从 1 起),被控侧据此
/// 丢弃重放/过期包。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEventMsg {
    pub session_id: u64,
    pub seq: u64,
    pub event: InputEvent,
}

/// 存活探针(双向,不刷新空闲计时)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteKeepAlive {
    pub session_id: u64,
}

/// 远控线消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteMessage {
    Request(RemoteRequest),
    Accept(RemoteAccept),
    Reject(RemoteReject),
    End(RemoteEnd),
    Input(InputEventMsg),
    KeepAlive(RemoteKeepAlive),
}

fn validate_text(s: &str, max: usize, allow_empty: bool) -> Result<()> {
    if s.len() > max || (!allow_empty && s.is_empty()) {
        return Err(Error::Arg("text field length out of range"));
    }
    if s.chars().any(|c| c.is_control() && c != '\n') {
        return Err(Error::Arg("control character in text field"));
    }
    Ok(())
}

impl RemoteMessage {
    fn validate(&self) -> Result<()> {
        match self {
            RemoteMessage::Request(r) => {
                if r.request_id == 0 {
                    return Err(Error::Arg("request_id must be nonzero"));
                }
                validate_fingerprint(&r.controller_fingerprint)?;
                validate_text(&r.controller_name, MAX_NAME_BYTES, true)?;
                validate_text(&r.reason, MAX_REASON_BYTES, true)?;
                match r.mode {
                    RequestMode::Interactive if r.password_proof.is_some() => {
                        return Err(Error::Arg("interactive request carries proof"));
                    }
                    _ => {}
                }
                Ok(())
            }
            RemoteMessage::Accept(a) => {
                if a.request_id == 0 || a.session_id == 0 {
                    return Err(Error::Arg("accept ids must be nonzero"));
                }
                validate_fingerprint(&a.host_fingerprint)?;
                validate_text(&a.host_name, MAX_NAME_BYTES, true)?;
                if a.displays.len() > MAX_DISPLAYS {
                    return Err(Error::Arg("too many displays"));
                }
                let mut ids = HashSet::new();
                for d in &a.displays {
                    d.validate()?;
                    if !ids.insert(d.id) {
                        return Err(Error::Arg("duplicate display id"));
                    }
                }
                Ok(())
            }
            RemoteMessage::Reject(r) => {
                if r.request_id == 0 {
                    return Err(Error::Arg("request_id must be nonzero"));
                }
                validate_text(&r.message, MAX_REASON_BYTES, true)
            }
            RemoteMessage::End(e) => {
                if e.session_id == 0 && e.request_id == 0 {
                    return Err(Error::Arg("end without session or request id"));
                }
                validate_text(&e.message, MAX_REASON_BYTES, true)
            }
            RemoteMessage::Input(m) => {
                if m.session_id == 0 || m.seq == 0 {
                    return Err(Error::Arg("input ids must be nonzero"));
                }
                m.event.validate()
            }
            RemoteMessage::KeepAlive(k) => {
                if k.session_id == 0 {
                    return Err(Error::Arg("session_id must be nonzero"));
                }
                Ok(())
            }
        }
    }

    /// 编码为一帧。非法消息(字段越界等)报 Arg,不产出字节。
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let (kind, payload) = match self {
            RemoteMessage::Request(r) => (1u8, encode_request(r)),
            RemoteMessage::Accept(a) => (2u8, encode_accept(a)),
            RemoteMessage::Reject(r) => (3u8, encode_reject(r)),
            RemoteMessage::End(e) => (4u8, encode_end(e)),
            RemoteMessage::Input(m) => (5u8, encode_input(m)),
            RemoteMessage::KeepAlive(k) => (6u8, k.session_id.to_le_bytes().to_vec()),
        };
        if payload.len() > MAX_PAYLOAD {
            return Err(Error::Arg("payload too large"));
        }
        let mut out = Vec::with_capacity(6 + payload.len());
        out.push(WIRE_VERSION);
        out.push(kind);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// 解码一帧,严格校验(见模块线格式说明)。
    /// 入参必须恰好是一帧;粘包/分包由传输层按长度头切分。
    pub fn decode(frame: &[u8]) -> Result<RemoteMessage> {
        if frame.len() < 6 {
            return Err(Error::Format("frame too short"));
        }
        if frame[0] != WIRE_VERSION {
            return Err(Error::Format("unsupported wire version"));
        }
        let kind = frame[1];
        let len = u32::from_le_bytes([frame[2], frame[3], frame[4], frame[5]]) as usize;
        if len > MAX_PAYLOAD {
            return Err(Error::Format("payload too large"));
        }
        if frame.len() != 6 + len {
            return Err(Error::Format("frame length mismatch"));
        }
        let mut rd = Reader::new(&frame[6..]);
        let msg = match kind {
            1 => RemoteMessage::Request(decode_request(&mut rd)?),
            2 => RemoteMessage::Accept(decode_accept(&mut rd)?),
            3 => RemoteMessage::Reject(decode_reject(&mut rd)?),
            4 => RemoteMessage::End(decode_end(&mut rd)?),
            5 => RemoteMessage::Input(decode_input(&mut rd)?),
            6 => RemoteMessage::KeepAlive(RemoteKeepAlive {
                session_id: rd.u64()?,
            }),
            _ => return Err(Error::Format("unknown message kind")),
        };
        rd.finish()?;
        // 字段级校验与编码侧共用;线上非法值统一归 Format。
        msg.validate()
            .map_err(|_| Error::Format("field value out of range"))?;
        Ok(msg)
    }
}

// ------------------------------------------------------------ 编解码原语

struct Writer(Vec<u8>);

impl Writer {
    fn new() -> Writer {
        Writer(Vec::new())
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.0.push(v as u8);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn string(&mut self, s: &str) {
        self.u16(s.len() as u16);
        self.0.extend_from_slice(s.as_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.buf.len() - self.pos < n {
            return Err(Error::Format("truncated payload"));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Format("invalid bool byte")),
        }
    }

    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }

    fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }

    fn string(&mut self, max: usize) -> Result<String> {
        let len = self.u16()? as usize;
        if len > max {
            return Err(Error::Format("string too long"));
        }
        let b = self.take(len)?;
        std::str::from_utf8(b)
            .map(|s| s.to_string())
            .map_err(|_| Error::Format("string not utf-8"))
    }

    fn bytes(&mut self, max: usize) -> Result<Vec<u8>> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(Error::Format("bytes too long"));
        }
        Ok(self.take(len)?.to_vec())
    }

    fn finish(self) -> Result<()> {
        if self.pos != self.buf.len() {
            return Err(Error::Format("trailing payload bytes"));
        }
        Ok(())
    }
}

fn encode_request(r: &RemoteRequest) -> Vec<u8> {
    let mut w = Writer::new();
    w.u64(r.request_id);
    w.string(&r.controller_fingerprint);
    w.string(&r.controller_name);
    w.u8(r.requested_capability.as_u8());
    w.bool(r.allow_downgrade);
    w.u8(r.requested_permissions.bits());
    w.u8(r.mode as u8);
    match &r.password_proof {
        Some(p) => {
            w.bool(true);
            w.0.extend_from_slice(p);
        }
        None => w.bool(false),
    }
    w.i64(r.created_ms);
    w.string(&r.reason);
    w.0
}

fn decode_request(rd: &mut Reader) -> Result<RemoteRequest> {
    let request_id = rd.u64()?;
    let controller_fingerprint = rd.string(64)?;
    let controller_name = rd.string(MAX_NAME_BYTES)?;
    let requested_capability = Capability::from_u8(rd.u8()?)?;
    let allow_downgrade = rd.bool()?;
    let requested_permissions = Permissions::from_bits(rd.u8()?)?;
    let mode = RequestMode::from_u8(rd.u8()?)?;
    let password_proof = if rd.bool()? {
        let b = rd.take(32)?;
        let mut p = [0u8; 32];
        p.copy_from_slice(b);
        Some(p)
    } else {
        None
    };
    let created_ms = rd.i64()?;
    let reason = rd.string(MAX_REASON_BYTES)?;
    Ok(RemoteRequest {
        request_id,
        controller_fingerprint,
        controller_name,
        requested_capability,
        allow_downgrade,
        requested_permissions,
        mode,
        password_proof,
        created_ms,
        reason,
    })
}

fn encode_accept(a: &RemoteAccept) -> Vec<u8> {
    let mut w = Writer::new();
    w.u64(a.request_id);
    w.u64(a.session_id);
    w.string(&a.host_fingerprint);
    w.string(&a.host_name);
    w.u8(a.granted_capability.as_u8());
    w.u8(a.granted_permissions.bits());
    w.u8(a.displays.len() as u8);
    for d in &a.displays {
        w.u16(d.id);
        w.u32(d.width_px);
        w.u32(d.height_px);
        w.u32(d.scale_milli);
        w.bool(d.primary);
    }
    w.u32(a.idle_timeout_ms);
    w.0
}

fn decode_accept(rd: &mut Reader) -> Result<RemoteAccept> {
    let request_id = rd.u64()?;
    let session_id = rd.u64()?;
    let host_fingerprint = rd.string(64)?;
    let host_name = rd.string(MAX_NAME_BYTES)?;
    let granted_capability = Capability::from_u8(rd.u8()?)?;
    let granted_permissions = Permissions::from_bits(rd.u8()?)?;
    let count = rd.u8()? as usize;
    if count > MAX_DISPLAYS {
        return Err(Error::Format("too many displays"));
    }
    let mut displays = Vec::with_capacity(count);
    for _ in 0..count {
        displays.push(DisplayInfo {
            id: rd.u16()?,
            width_px: rd.u32()?,
            height_px: rd.u32()?,
            scale_milli: rd.u32()?,
            primary: rd.bool()?,
        });
    }
    let idle_timeout_ms = rd.u32()?;
    Ok(RemoteAccept {
        request_id,
        session_id,
        host_fingerprint,
        host_name,
        granted_capability,
        granted_permissions,
        displays,
        idle_timeout_ms,
    })
}

fn encode_reject(r: &RemoteReject) -> Vec<u8> {
    let mut w = Writer::new();
    w.u64(r.request_id);
    w.u8(r.reason as u8);
    w.string(&r.message);
    w.0
}

fn decode_reject(rd: &mut Reader) -> Result<RemoteReject> {
    Ok(RemoteReject {
        request_id: rd.u64()?,
        reason: RejectReason::from_u8(rd.u8()?)?,
        message: rd.string(MAX_REASON_BYTES)?,
    })
}

fn encode_end(e: &RemoteEnd) -> Vec<u8> {
    let mut w = Writer::new();
    w.u64(e.session_id);
    w.u64(e.request_id);
    w.u8(e.reason as u8);
    w.string(&e.message);
    w.0
}

fn decode_end(rd: &mut Reader) -> Result<RemoteEnd> {
    Ok(RemoteEnd {
        session_id: rd.u64()?,
        request_id: rd.u64()?,
        reason: EndReason::from_u8(rd.u8()?)?,
        message: rd.string(MAX_REASON_BYTES)?,
    })
}

fn encode_input(m: &InputEventMsg) -> Vec<u8> {
    let mut w = Writer::new();
    w.u64(m.session_id);
    w.u64(m.seq);
    match &m.event {
        InputEvent::MouseMove { display_id, x, y } => {
            w.u8(0);
            w.u16(*display_id);
            w.u32(*x);
            w.u32(*y);
        }
        InputEvent::MouseButton {
            display_id,
            x,
            y,
            button,
            pressed,
            click_count,
        } => {
            w.u8(1);
            w.u16(*display_id);
            w.u32(*x);
            w.u32(*y);
            w.u8(*button as u8);
            w.bool(*pressed);
            w.u8(*click_count);
        }
        InputEvent::Wheel {
            display_id,
            x,
            y,
            delta_x_milli,
            delta_y_milli,
        } => {
            w.u8(2);
            w.u16(*display_id);
            w.u32(*x);
            w.u32(*y);
            w.i32(*delta_x_milli);
            w.i32(*delta_y_milli);
        }
        InputEvent::Key {
            code,
            pressed,
            modifiers,
        } => {
            w.u8(3);
            w.u32(*code);
            w.bool(*pressed);
            w.u16(modifiers.bits());
        }
        InputEvent::TextInput { text } => {
            w.u8(4);
            w.string(text);
        }
        InputEvent::Clipboard { format, data } => {
            w.u8(5);
            w.u8(*format as u8);
            w.bytes(data);
        }
        InputEvent::FileDrag {
            phase,
            display_id,
            x,
            y,
            file_count,
            total_bytes,
        } => {
            w.u8(6);
            w.u8(*phase as u8);
            w.u16(*display_id);
            w.u32(*x);
            w.u32(*y);
            w.u16(*file_count);
            w.u64(*total_bytes);
        }
        InputEvent::Annotation {
            kind,
            display_id,
            x,
            y,
            color_rgba,
        } => {
            w.u8(7);
            w.u8(*kind as u8);
            w.u16(*display_id);
            w.u32(*x);
            w.u32(*y);
            w.u32(*color_rgba);
        }
    }
    w.0
}

fn decode_input(rd: &mut Reader) -> Result<InputEventMsg> {
    let session_id = rd.u64()?;
    let seq = rd.u64()?;
    let event = match rd.u8()? {
        0 => InputEvent::MouseMove {
            display_id: rd.u16()?,
            x: rd.u32()?,
            y: rd.u32()?,
        },
        1 => InputEvent::MouseButton {
            display_id: rd.u16()?,
            x: rd.u32()?,
            y: rd.u32()?,
            button: MouseButton::from_u8(rd.u8()?)?,
            pressed: rd.bool()?,
            click_count: rd.u8()?,
        },
        2 => InputEvent::Wheel {
            display_id: rd.u16()?,
            x: rd.u32()?,
            y: rd.u32()?,
            delta_x_milli: rd.i32()?,
            delta_y_milli: rd.i32()?,
        },
        3 => InputEvent::Key {
            code: rd.u32()?,
            pressed: rd.bool()?,
            modifiers: Modifiers::from_bits(rd.u16()?)?,
        },
        4 => InputEvent::TextInput {
            text: rd.string(MAX_TEXT_BYTES)?,
        },
        5 => InputEvent::Clipboard {
            format: ClipboardFormat::from_u8(rd.u8()?)?,
            data: rd.bytes(MAX_CLIPBOARD_BYTES)?,
        },
        6 => InputEvent::FileDrag {
            phase: DragPhase::from_u8(rd.u8()?)?,
            display_id: rd.u16()?,
            x: rd.u32()?,
            y: rd.u32()?,
            file_count: rd.u16()?,
            total_bytes: rd.u64()?,
        },
        7 => InputEvent::Annotation {
            kind: AnnotationKind::from_u8(rd.u8()?)?,
            display_id: rd.u16()?,
            x: rd.u32()?,
            y: rd.u32()?,
            color_rgba: rd.u32()?,
        },
        _ => return Err(Error::Format("unknown input event kind")),
    };
    Ok(InputEventMsg {
        session_id,
        seq,
        event,
    })
}

// ------------------------------------------------------------ 无人值守密码

/// 无人值守校验值:被控端落盘保存,主控端临时算出后生成证明。
/// `SHA256(domain || host_fingerprint || password)`,被控指纹
/// 起每机唯一盐作用。注意:此值对本协议是密码等价物,须存
/// 受保护存储(见模块信任模型)。
pub fn unattended_verifier(host_fingerprint: &str, password: &str) -> [u8; 32] {
    let mut buf = Vec::with_capacity(64 + password.len());
    buf.extend_from_slice(b"littlelaw-remote-pw-inner-v1\0");
    buf.extend_from_slice(host_fingerprint.as_bytes());
    buf.push(0);
    buf.extend_from_slice(password.as_bytes());
    llcrypto::sha256(&buf)
}

/// 无人值守证明:绑定本次 request_id、双方指纹与创建时间,
/// 截获后无法换设备/换申请重放(被控端另查新鲜度与已用 id)。
pub fn password_proof(
    verifier: &[u8; 32],
    request_id: u64,
    controller_fingerprint: &str,
    host_fingerprint: &str,
    created_ms: i64,
) -> [u8; 32] {
    let mut buf = Vec::with_capacity(256);
    buf.extend_from_slice(b"littlelaw-remote-pw-proof-v1\0");
    buf.extend_from_slice(verifier);
    buf.extend_from_slice(&request_id.to_le_bytes());
    buf.extend_from_slice(controller_fingerprint.as_bytes());
    buf.push(0);
    buf.extend_from_slice(host_fingerprint.as_bytes());
    buf.push(0);
    buf.extend_from_slice(&created_ms.to_le_bytes());
    llcrypto::sha256(&buf)
}

/// 常量时间相等比较(长度不同直接 false,长度非秘密)。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn random_u64_nonzero() -> Result<u64> {
    for _ in 0..4 {
        let mut b = [0u8; 8];
        if !llcrypto::random_bytes(&mut b) {
            return Err(Error::Io("random source failed".to_string()));
        }
        let v = u64::from_le_bytes(b);
        if v != 0 {
            return Ok(v);
        }
    }
    Err(Error::Io("random source failed".to_string()))
}

// ------------------------------------------------------------ 日志

/// 日志条目类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogKind {
    RequestSent,
    RequestReceived,
    RequestRejected,
    RequestExpired,
    RequestCancelled,
    SessionStarted,
    SessionEnded,
    /// 注入事件(全量,摘要见 InputEvent::log_summary)。
    InputInjected,
    InputDropped,
    ClipboardSent,
    PasswordFailed,
    MessageDropped,
}

impl LogKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LogKind::RequestSent => "request_sent",
            LogKind::RequestReceived => "request_received",
            LogKind::RequestRejected => "request_rejected",
            LogKind::RequestExpired => "request_expired",
            LogKind::RequestCancelled => "request_cancelled",
            LogKind::SessionStarted => "session_started",
            LogKind::SessionEnded => "session_ended",
            LogKind::InputInjected => "input_injected",
            LogKind::InputDropped => "input_dropped",
            LogKind::ClipboardSent => "clipboard_sent",
            LogKind::PasswordFailed => "password_failed",
            LogKind::MessageDropped => "message_dropped",
        }
    }
}

/// 一条远控日志。不含剪贴板/文本内容,但含按键码,按敏感保管。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub ts_ms: i64,
    /// 0 = 无会话(申请阶段)。
    pub session_id: u64,
    /// 对端指纹(被控侧为主控,主控侧为被控)。
    pub peer_fingerprint: String,
    pub kind: LogKind,
    pub detail: String,
}

/// 日志落盘接口:调用方实现后经镜像回调或排空内存日志持久化。
pub trait LogSink {
    fn append(&mut self, entry: &LogEntry);
}

/// 内存日志:Vec + 条数上限 + 导出(JSON 行 / 文本行)。
/// 超出上限丢最旧并计数,导出时在首行标注丢弃数,不静默丢失。
#[derive(Debug, Clone)]
pub struct MemoryLog {
    entries: VecDeque<LogEntry>,
    dropped: u64,
    cap: usize,
}

impl Default for MemoryLog {
    fn default() -> Self {
        MemoryLog::new()
    }
}

impl MemoryLog {
    pub fn new() -> MemoryLog {
        MemoryLog::with_cap(DEFAULT_LOG_CAP)
    }

    pub fn with_cap(cap: usize) -> MemoryLog {
        MemoryLog {
            entries: VecDeque::new(),
            dropped: 0,
            cap: cap.max(1),
        }
    }

    pub fn entries(&self) -> &VecDeque<LogEntry> {
        &self.entries
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 排空并返回全部条目(调用方落盘),丢弃计数清零。
    pub fn drain(&mut self) -> Vec<LogEntry> {
        self.dropped = 0;
        self.entries.drain(..).collect()
    }

    /// 导出为 JSON Lines(每行一条;有丢弃时首行为标注行)。
    pub fn export_json_lines(&self) -> String {
        let mut out = String::new();
        if self.dropped > 0 {
            out.push_str(&format!("{{\"dropped\":{}}}\n", self.dropped));
        }
        for e in &self.entries {
            out.push_str(&format!(
                "{{\"ts_ms\":{},\"session_id\":{},\"peer\":{},\"kind\":{},\"detail\":{}}}\n",
                e.ts_ms,
                e.session_id,
                json_escape(&e.peer_fingerprint),
                json_escape(e.kind.as_str()),
                json_escape(&e.detail),
            ));
        }
        out
    }

    /// 导出为人类可读文本行。
    pub fn export_text_lines(&self) -> String {
        let mut out = String::new();
        if self.dropped > 0 {
            out.push_str(&format!("# dropped {} oldest entries\n", self.dropped));
        }
        for e in &self.entries {
            out.push_str(&format!(
                "{} session={} peer={} {} {}\n",
                e.ts_ms,
                e.session_id,
                short_fingerprint(&e.peer_fingerprint),
                e.kind.as_str(),
                e.detail,
            ));
        }
        out
    }
}

impl LogSink for MemoryLog {
    fn append(&mut self, entry: &LogEntry) {
        if self.entries.len() >= self.cap {
            self.entries.pop_front();
            self.dropped += 1;
        }
        self.entries.push_back(entry.clone());
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ------------------------------------------------------------ 配对关系注入

/// 已配对设备查询(由 store/pairing 层实现注入)。
/// 入参恒为传输层认证指纹。
pub trait PairedPeers {
    fn is_paired(&self, fingerprint: &str) -> bool;
}

impl PairedPeers for HashSet<String> {
    fn is_paired(&self, fingerprint: &str) -> bool {
        self.contains(fingerprint)
    }
}

impl PairedPeers for Vec<String> {
    fn is_paired(&self, fingerprint: &str) -> bool {
        self.iter().any(|f| f == fingerprint)
    }
}

impl<F: Fn(&str) -> bool> PairedPeers for F {
    fn is_paired(&self, fingerprint: &str) -> bool {
        self(fingerprint)
    }
}

// ------------------------------------------------------------ 会话视图

/// 已建立会话的公开信息(UI 指示/记录用)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub session_id: u64,
    /// 对端指纹(被控侧为主控,主控侧为被控)。
    pub peer_fingerprint: String,
    pub peer_name: String,
    pub capability: Capability,
    pub permissions: Permissions,
    pub started_ms: i64,
    /// 是否无人值守免弹窗建立。
    pub unattended: bool,
    pub safety_code: String,
}

/// 被控端常驻指示:会话期间恒存在,UI 必须醒目显示并提供
/// 一键断开([`RemoteHost::end_session`])。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIndicator {
    pub session: SessionInfo,
    pub last_activity_ms: i64,
    /// 对端最近任意有效消息时间(含 KeepAlive),判存活用。
    pub last_seen_ms: i64,
}

/// 待授权申请视图(弹窗展示 + 订阅回放)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRequest {
    pub request: RemoteRequest,
    pub received_ms: i64,
    pub deadline_ms: i64,
    /// 按当前策略预估的授予能力/权限(accept 时再复核)。
    pub granted_capability: Capability,
    pub granted_permissions: Permissions,
    pub safety_code: String,
    pub short_fingerprint: String,
}

// ------------------------------------------------------------ 被控侧

/// 被控端配置。
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub fingerprint: String,
    pub name: String,
    /// 本机平台能力(iOS 恒 ViewOnly,Android Accessibility,
    /// 桌面 FullControl)。
    pub capability: Capability,
    /// 显示器表(Accept 下发);非空时输入 display_id 必须在表内,
    /// 空表表示平台未声明,被控侧不校验 display_id。
    pub displays: Vec<DisplayInfo>,
    /// 策略允许的权限上限(默认仅 ANNOTATE,剪贴板/文件拖拽
    /// 需显式开启)。
    pub allowed_permissions: Permissions,
    /// 会话空闲超时(无输入),None = 不限。
    pub idle_timeout_ms: Option<i64>,
    /// 待授权超时,默认 [`REQUEST_TIMEOUT_MS`]。
    pub request_timeout_ms: i64,
    /// 无人值守授予能力上限(默认 FullControl,可收紧)。
    pub unattended_capability_cap: Capability,
}

impl HostConfig {
    pub fn new(fingerprint: &str, name: &str, capability: Capability) -> HostConfig {
        HostConfig {
            fingerprint: fingerprint.to_string(),
            name: name.to_string(),
            capability,
            displays: Vec::new(),
            allowed_permissions: Permissions::ANNOTATE,
            idle_timeout_ms: None,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
            unattended_capability_cap: Capability::FullControl,
        }
    }

    fn validate(&self) -> Result<()> {
        validate_fingerprint(&self.fingerprint)?;
        validate_text(&self.name, MAX_NAME_BYTES, true)?;
        if self.displays.len() > MAX_DISPLAYS {
            return Err(Error::Arg("too many displays"));
        }
        let mut ids = HashSet::new();
        for d in &self.displays {
            d.validate()?;
            if !ids.insert(d.id) {
                return Err(Error::Arg("duplicate display id"));
            }
        }
        if !(1..=600_000).contains(&self.request_timeout_ms) {
            return Err(Error::Arg("invalid request timeout"));
        }
        if let Some(idle) = self.idle_timeout_ms {
            if !(1..=86_400_000).contains(&idle) {
                return Err(Error::Arg("invalid idle timeout"));
            }
        }
        Ok(())
    }
}

/// 被控侧事件(通知 UI/注入层)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    /// 新待授权申请,UI 弹窗(显示名字/短码/安全码/授予预览)。
    /// 重复申请(同 request_id)重放此事件,不重复弹窗计数。
    RequestReceived(PendingRequest),
    RequestRejected {
        request_id: u64,
        peer_fingerprint: String,
        reason: RejectReason,
    },
    RequestExpired {
        request_id: u64,
        peer_fingerprint: String,
    },
    RequestCancelled {
        request_id: u64,
        peer_fingerprint: String,
    },
    SessionStarted(SessionInfo),
    SessionEnded {
        session_id: u64,
        peer_fingerprint: String,
        reason: EndReason,
        duration_ms: i64,
    },
    /// 已通过能力/权限/序号校验的输入事件,平台层执行注入
    /// (标注则绘制,剪贴板则写入,拖拽标记则提示)。
    Input(InputEvent),
    InputDropped {
        summary: String,
        reason: &'static str,
    },
    PasswordFailed {
        peer_fingerprint: String,
        failures: u32,
        locked_until_ms: Option<i64>,
    },
    MessageDropped {
        detail: String,
    },
}

/// 被控侧处理结果:要发回对端的消息 + 本地事件。
#[derive(Debug, Default)]
pub struct HostOutcome {
    pub send: Vec<RemoteMessage>,
    pub events: Vec<HostEvent>,
}

struct Pending {
    request: RemoteRequest,
    received_ms: i64,
    deadline_ms: i64,
    granted_capability: Capability,
    granted_permissions: Permissions,
}

struct ActiveSession {
    info: SessionInfo,
    last_activity_ms: i64,
    last_seen_ms: i64,
    last_pointer_seq: u64,
    last_reliable_seq: u64,
    next_out_seq: u64,
}

/// 被控端状态机:Idle → Pending(待授权)→ Active(会话中)→ Idle。
/// 同时至多一个待授权申请/一个会话,其余申请回 Busy。
pub struct RemoteHost {
    config: HostConfig,
    paired: Box<dyn PairedPeers + Send>,
    /// 公网远控临时授权指纹(remote_public 验证码校验通过后
    /// 由上层登记,见 [`RemoteHost::authorize_public_peer`]);
    /// 与已配对同等通过 on_request 的配对门,但不落 store、
    /// 不构成配对关系,会话结束/拒绝后上层必须撤销。
    public_authorized: HashSet<String>,
    pending: Option<Pending>,
    session: Option<ActiveSession>,
    unattended_enabled: bool,
    unattended_verifier: Option<[u8; 32]>,
    pw_failures: HashMap<String, (u32, i64)>,
    used_proofs: Vec<(String, u64, i64)>,
    reject_cooldown_until: HashMap<String, i64>,
    last_pending_at: HashMap<String, i64>,
    log: MemoryLog,
    log_mirror: Option<Box<dyn FnMut(&LogEntry) + Send>>,
}

impl RemoteHost {
    pub fn new(
        config: HostConfig,
        paired: Box<dyn PairedPeers + Send>,
    ) -> Result<RemoteHost> {
        config.validate()?;
        Ok(RemoteHost {
            config,
            paired,
            public_authorized: HashSet::new(),
            pending: None,
            session: None,
            unattended_enabled: false,
            unattended_verifier: None,
            pw_failures: HashMap::new(),
            used_proofs: Vec::new(),
            reject_cooldown_until: HashMap::new(),
            last_pending_at: HashMap::new(),
            log: MemoryLog::new(),
            log_mirror: None,
        })
    }

    pub fn set_paired(&mut self, paired: Box<dyn PairedPeers + Send>) {
        self.paired = paired;
    }

    /// 登记公网远控临时授权:remote_public 一次性验证码校验
    /// 通过后调用,使该指纹的 Interactive 申请通过配对门
    /// (后续仍走弹窗确认/能力权限收紧/序号防重放全套门控)。
    /// 授权只对本次申请/会话有效,上层在拒绝/过期/会话结束
    /// 后调 [`RemoteHost::revoke_public_peer`] 撤销;不登记
    /// store,不产生配对关系。指纹非法直接忽略(不放行)。
    pub fn authorize_public_peer(&mut self, fingerprint: &str) {
        if is_valid_fingerprint(fingerprint) {
            self.public_authorized.insert(fingerprint.to_string());
        }
    }

    /// 撤销公网临时授权(幂等)。
    pub fn revoke_public_peer(&mut self, fingerprint: &str) {
        self.public_authorized.remove(fingerprint);
    }

    /// 该指纹是否持有公网临时授权(诊断/测试用)。
    pub fn is_public_authorized(&self, fingerprint: &str) -> bool {
        self.public_authorized.contains(fingerprint)
    }

    /// 更新平台能力/显示器/策略(会话中修改只影响后续申请与
    /// 输入校验的显示器表,不追溯已授予能力)。
    pub fn update_config(&mut self, config: HostConfig) -> Result<()> {
        config.validate()?;
        if config.fingerprint != self.config.fingerprint {
            return Err(Error::Arg("host fingerprint cannot change"));
        }
        self.config = config;
        Ok(())
    }

    /// 日志镜像回调(每条日志同步回调,供即时落盘)。
    pub fn set_log_mirror(&mut self, mirror: Box<dyn FnMut(&LogEntry) + Send>) {
        self.log_mirror = Some(mirror);
    }

    pub fn log(&self) -> &MemoryLog {
        &self.log
    }

    /// 排空内存日志(落盘后调用)。
    pub fn drain_log(&mut self) -> Vec<LogEntry> {
        self.log.drain()
    }

    // ---- 无人值守设置 ----

    /// 设置/清除无人值守密码。Some 设密码并开启,None 清除并关闭。
    /// 密码明文不保存,只存校验值。
    pub fn set_unattended_password(&mut self, password: Option<&str>) -> Result<()> {
        match password {
            Some(pw) => {
                if pw.len() < PASSWORD_MIN_BYTES {
                    return Err(Error::Arg("unattended password too short"));
                }
                self.unattended_verifier =
                    Some(unattended_verifier(&self.config.fingerprint, pw));
                self.unattended_enabled = true;
            }
            None => {
                self.unattended_verifier = None;
                self.unattended_enabled = false;
            }
        }
        Ok(())
    }

    /// 从持久化恢复无人值守状态(校验值由
    /// [`RemoteHost::unattended_verifier`] 导出)。
    pub fn restore_unattended(&mut self, enabled: bool, verifier: Option<[u8; 32]>) {
        self.unattended_verifier = verifier;
        self.unattended_enabled = enabled && verifier.is_some();
    }

    pub fn set_unattended_enabled(&mut self, enabled: bool) -> Result<()> {
        if enabled && self.unattended_verifier.is_none() {
            return Err(Error::Arg("unattended password not set"));
        }
        self.unattended_enabled = enabled;
        Ok(())
    }

    /// (是否开启, 是否已设密码)。
    pub fn unattended_status(&self) -> (bool, bool) {
        (self.unattended_enabled, self.unattended_verifier.is_some())
    }

    /// 导出校验值供持久化(密码等价物,存受保护存储)。
    pub fn unattended_verifier(&self) -> Option<[u8; 32]> {
        self.unattended_verifier
    }

    // ---- 状态视图(订阅回放) ----

    /// 当前待授权申请(无则 None)。UI 订阅晚到时先调此回放弹窗。
    pub fn pending_request(&self) -> Option<PendingRequest> {
        self.pending.as_ref().map(|p| self.pending_view(p))
    }

    /// 常驻指示:会话中恒为 Some,UI 必须显示 + 一键断开。
    pub fn indicator(&self) -> Option<SessionIndicator> {
        self.session.as_ref().map(|s| SessionIndicator {
            session: s.info.clone(),
            last_activity_ms: s.last_activity_ms,
            last_seen_ms: s.last_seen_ms,
        })
    }

    pub fn session_info(&self) -> Option<SessionInfo> {
        self.session.as_ref().map(|s| s.info.clone())
    }

    fn pending_view(&self, p: &Pending) -> PendingRequest {
        PendingRequest {
            request: p.request.clone(),
            received_ms: p.received_ms,
            deadline_ms: p.deadline_ms,
            granted_capability: p.granted_capability,
            granted_permissions: p.granted_permissions,
            safety_code: safety_code(
                &self.config.fingerprint,
                &p.request.controller_fingerprint,
            ),
            short_fingerprint: short_fingerprint(&p.request.controller_fingerprint),
        }
    }

    fn push_log(
        &mut self,
        ts_ms: i64,
        session_id: u64,
        peer: &str,
        kind: LogKind,
        detail: String,
    ) {
        let entry = LogEntry {
            ts_ms,
            session_id,
            peer_fingerprint: peer.to_string(),
            kind,
            detail,
        };
        self.log.append(&entry);
        if let Some(mirror) = self.log_mirror.as_mut() {
            mirror(&entry);
        }
    }

    fn granted_for(&self, req: &RemoteRequest) -> (Capability, Permissions) {
        let cap_limit = if req.mode == RequestMode::Unattended {
            self.config.unattended_capability_cap
        } else {
            Capability::FullControl
        };
        let cap = req
            .requested_capability
            .min(self.config.capability)
            .min(cap_limit);
        let perm = req
            .requested_permissions
            .intersect(self.config.allowed_permissions);
        (cap, perm)
    }

    pub(crate) fn reject_outcome(
        &mut self,
        now_ms: i64,
        req: &RemoteRequest,
        reason: RejectReason,
        message: &str,
    ) -> HostOutcome {
        self.push_log(
            now_ms,
            0,
            &req.controller_fingerprint,
            LogKind::RequestRejected,
            format!(
                "request {} {} {}",
                req.request_id,
                reason.as_str(),
                req.controller_name
            ),
        );
        HostOutcome {
            send: vec![RemoteMessage::Reject(RemoteReject {
                request_id: req.request_id,
                reason,
                message: message.to_string(),
            })],
            events: vec![HostEvent::RequestRejected {
                request_id: req.request_id,
                peer_fingerprint: req.controller_fingerprint.clone(),
                reason,
            }],
        }
    }

    /// Use the paired owner's scope for exactly one unattended request.
    /// Interactive responses and the next peer must not inherit its privileges.
    pub(crate) fn on_trusted_message(
        &mut self,
        fingerprint: &str,
        msg: RemoteMessage,
        now_ms: i64,
        capability: Capability,
        permissions: Permissions,
        verifier: [u8; 32],
    ) -> HostOutcome {
        debug_assert!(matches!(&msg, RemoteMessage::Request(r) if r.mode == RequestMode::Unattended));
        let previous = (self.config.capability, self.config.allowed_permissions);
        self.config.capability = capability;
        self.config.allowed_permissions = permissions;
        self.restore_unattended(true, Some(verifier));
        let outcome = self.on_message(fingerprint, msg, now_ms);
        self.restore_unattended(false, None);
        (self.config.capability, self.config.allowed_permissions) = previous;
        outcome
    }

    /// 处理对端消息。`authenticated_fingerprint` 必须来自传输层
    /// 认证(见模块信任模型),不能取消息内自报值。
    pub fn on_message(
        &mut self,
        authenticated_fingerprint: &str,
        msg: RemoteMessage,
        now_ms: i64,
    ) -> HostOutcome {
        match msg {
            RemoteMessage::Request(req) => {
                self.on_request(authenticated_fingerprint, req, now_ms)
            }
            RemoteMessage::Input(m) => self.on_input(authenticated_fingerprint, m, now_ms),
            RemoteMessage::End(e) => self.on_end(authenticated_fingerprint, e, now_ms),
            RemoteMessage::KeepAlive(k) => {
                self.on_keep_alive(authenticated_fingerprint, k, now_ms)
            }
            RemoteMessage::Accept(_) | RemoteMessage::Reject(_) => {
                self.drop_message(
                    now_ms,
                    authenticated_fingerprint,
                    "unexpected accept/reject at host",
                )
            }
        }
    }

    fn drop_message(&mut self, now_ms: i64, peer: &str, detail: &str) -> HostOutcome {
        self.push_log(
            now_ms,
            self.session.as_ref().map(|s| s.info.session_id).unwrap_or(0),
            peer,
            LogKind::MessageDropped,
            detail.to_string(),
        );
        HostOutcome {
            send: Vec::new(),
            events: vec![HostEvent::MessageDropped {
                detail: detail.to_string(),
            }],
        }
    }

    fn on_request(
        &mut self,
        auth_fp: &str,
        req: RemoteRequest,
        now_ms: i64,
    ) -> HostOutcome {
        // 先清理过期挂起,避免 Busy 误伤。
        let mut out = self.expire_pending(now_ms);

        if !is_valid_fingerprint(auth_fp) || req.controller_fingerprint != auth_fp {
            let mut o = self.reject_outcome(
                now_ms,
                &req,
                RejectReason::FingerprintMismatch,
                "fingerprint mismatch",
            );
            out.send.append(&mut o.send);
            out.events.append(&mut o.events);
            return out;
        }
        if !self.paired.is_paired(auth_fp) && !self.public_authorized.contains(auth_fp) {
            let mut o =
                self.reject_outcome(now_ms, &req, RejectReason::NotPaired, "not paired");
            out.send.append(&mut o.send);
            out.events.append(&mut o.events);
            return out;
        }
        // 同一申请重发(传输重试):回放待授权事件,不重复登记。
        if let Some(p) = &self.pending {
            if p.request.controller_fingerprint == auth_fp
                && p.request.request_id == req.request_id
            {
                out.events.push(HostEvent::RequestReceived(self.pending_view(p)));
                return out;
            }
        }
        if let Some(until) = self.reject_cooldown_until.get(auth_fp) {
            if now_ms < *until {
                let mut o = self.reject_outcome(
                    now_ms,
                    &req,
                    RejectReason::RateLimited,
                    "request cooldown",
                );
                out.send.append(&mut o.send);
                out.events.append(&mut o.events);
                return out;
            }
        }
        if self.pending.is_some() || self.session.is_some() {
            let mut o =
                self.reject_outcome(now_ms, &req, RejectReason::Busy, "host busy");
            out.send.append(&mut o.send);
            out.events.append(&mut o.events);
            return out;
        }

        let (granted_cap, granted_perm) = self.granted_for(&req);
        if !req.allow_downgrade
            && (granted_cap < req.requested_capability
                || granted_perm != req.requested_permissions)
        {
            let mut o = self.reject_outcome(
                now_ms,
                &req,
                RejectReason::CapabilityUnavailable,
                "requested capability unavailable",
            );
            out.send.append(&mut o.send);
            out.events.append(&mut o.events);
            return out;
        }

        match req.mode {
            RequestMode::Interactive => {
                // 申请-取消循环防弹窗轰炸:同设备两次进待授权
                // 至少间隔 2s(重复同 request_id 已在前面回放)。
                if let Some(last) = self.last_pending_at.get(auth_fp) {
                    if now_ms.saturating_sub(*last) < 2_000 {
                        let mut o = self.reject_outcome(
                            now_ms,
                            &req,
                            RejectReason::RateLimited,
                            "request too frequent",
                        );
                        out.send.append(&mut o.send);
                        out.events.append(&mut o.events);
                        return out;
                    }
                }
                self.last_pending_at.insert(auth_fp.to_string(), now_ms);
                let pending = Pending {
                    received_ms: now_ms,
                    deadline_ms: now_ms.saturating_add(self.config.request_timeout_ms),
                    granted_capability: granted_cap,
                    granted_permissions: granted_perm,
                    request: req,
                };
                self.push_log(
                    now_ms,
                    0,
                    &pending.request.controller_fingerprint,
                    LogKind::RequestReceived,
                    format!(
                        "request {} interactive cap={:?} perm={:#x} name={}",
                        pending.request.request_id,
                        granted_cap,
                        granted_perm.bits(),
                        pending.request.controller_name
                    ),
                );
                let view = self.pending_view(&pending);
                self.pending = Some(pending);
                out.events.push(HostEvent::RequestReceived(view));
                out
            }
            RequestMode::Unattended => {
                let mut o = self.on_unattended_request(req, granted_cap, granted_perm, now_ms);
                out.send.append(&mut o.send);
                out.events.append(&mut o.events);
                out
            }
        }
    }

    fn on_unattended_request(
        &mut self,
        req: RemoteRequest,
        granted_cap: Capability,
        granted_perm: Permissions,
        now_ms: i64,
    ) -> HostOutcome {
        let fp = req.controller_fingerprint.clone();
        if !self.unattended_enabled || self.unattended_verifier.is_none() {
            return self.reject_outcome(
                now_ms,
                &req,
                RejectReason::UnattendedDisabled,
                "unattended access disabled",
            );
        }
        if let Some((_, locked_until)) = self.pw_failures.get(&fp) {
            if now_ms < *locked_until {
                return self.reject_outcome(
                    now_ms,
                    &req,
                    RejectReason::RateLimited,
                    "password attempts locked",
                );
            }
        }
        let proof = match req.password_proof {
            Some(p) => p,
            None => {
                return self.reject_outcome(
                    now_ms,
                    &req,
                    RejectReason::PasswordRequired,
                    "password required",
                )
            }
        };
        if (now_ms - req.created_ms).abs() > UNATTENDED_FRESHNESS_MS {
            return self.reject_outcome(
                now_ms,
                &req,
                RejectReason::ProtocolError,
                "stale request, check clock",
            );
        }
        self.used_proofs
            .retain(|(_, _, ts)| now_ms - *ts <= UNATTENDED_FRESHNESS_MS);
        if self
            .used_proofs
            .iter()
            .any(|(f, id, _)| f == &fp && *id == req.request_id)
        {
            return self.reject_outcome(
                now_ms,
                &req,
                RejectReason::ProtocolError,
                "replayed request",
            );
        }
        let verifier = self.unattended_verifier.expect("checked above");
        let expected = password_proof(
            &verifier,
            req.request_id,
            &fp,
            &self.config.fingerprint,
            req.created_ms,
        );
        if !constant_time_eq(&proof, &expected) {
            let entry = self.pw_failures.entry(fp.clone()).or_insert((0, 0));
            entry.0 += 1;
            let failures = entry.0;
            let locked_until = if failures >= PASSWORD_MAX_FAILURES {
                entry.1 = now_ms.saturating_add(PASSWORD_LOCKOUT_MS);
                entry.0 = 0;
                Some(entry.1)
            } else {
                None
            };
            self.push_log(
                now_ms,
                0,
                &fp,
                LogKind::PasswordFailed,
                format!("unattended password failed x{failures}"),
            );
            let mut out = self.reject_outcome(
                now_ms,
                &req,
                RejectReason::PasswordIncorrect,
                "incorrect password",
            );
            out.events.push(HostEvent::PasswordFailed {
                peer_fingerprint: fp,
                failures,
                locked_until_ms: locked_until,
            });
            return out;
        }
        // 成功:清失败计数,登记已用证明防重放,免弹窗建会话。
        self.pw_failures.remove(&fp);
        self.used_proofs.push((fp, req.request_id, now_ms));
        if self.used_proofs.len() > 1024 {
            self.used_proofs.remove(0);
        }
        self.push_log(
            now_ms,
            0,
            &req.controller_fingerprint,
            LogKind::RequestReceived,
            format!(
                "request {} unattended cap={:?} perm={:#x} name={}",
                req.request_id,
                granted_cap,
                granted_perm.bits(),
                req.controller_name
            ),
        );
        match self.start_session(&req, granted_cap, granted_perm, true, now_ms) {
            Ok(out) => out,
            Err(_) => self.reject_outcome(
                now_ms,
                &req,
                RejectReason::ProtocolError,
                "session setup failed",
            ),
        }
    }

    fn start_session(
        &mut self,
        req: &RemoteRequest,
        granted_cap: Capability,
        granted_perm: Permissions,
        unattended: bool,
        now_ms: i64,
    ) -> Result<HostOutcome> {
        let session_id = random_u64_nonzero()?;
        let info = SessionInfo {
            session_id,
            peer_fingerprint: req.controller_fingerprint.clone(),
            peer_name: req.controller_name.clone(),
            capability: granted_cap,
            permissions: granted_perm,
            started_ms: now_ms,
            unattended,
            safety_code: safety_code(
                &self.config.fingerprint,
                &req.controller_fingerprint,
            ),
        };
        self.session = Some(ActiveSession {
            info: info.clone(),
            last_activity_ms: now_ms,
            last_seen_ms: now_ms,
            last_pointer_seq: 0,
            last_reliable_seq: 0,
            next_out_seq: 1,
        });
        self.push_log(
            now_ms,
            session_id,
            &req.controller_fingerprint,
            LogKind::SessionStarted,
            format!(
                "cap={:?} perm={:#x} unattended={} name={}",
                granted_cap,
                granted_perm.bits(),
                unattended,
                req.controller_name
            ),
        );
        Ok(HostOutcome {
            send: vec![RemoteMessage::Accept(RemoteAccept {
                request_id: req.request_id,
                session_id,
                host_fingerprint: self.config.fingerprint.clone(),
                host_name: self.config.name.clone(),
                granted_capability: granted_cap,
                granted_permissions: granted_perm,
                displays: self.config.displays.clone(),
                idle_timeout_ms: self
                    .config
                    .idle_timeout_ms
                    .map(|v| v.min(u32::MAX as i64) as u32)
                    .unwrap_or(0),
            })],
            events: vec![HostEvent::SessionStarted(info)],
        })
    }

    /// 被控用户同意待授权申请。无待授权报 Arg;
    /// 已过期则按超时拒绝处理并返回对应 outcome。
    pub fn accept(&mut self, now_ms: i64) -> Result<HostOutcome> {
        let expired = self.expire_pending(now_ms);
        if !expired.events.is_empty() {
            return Ok(expired);
        }
        let pending = self
            .pending
            .take()
            .ok_or(Error::Arg("no pending request"))?;
        // 授权时按当前策略复核(申请后策略可能收紧)。
        let (granted_cap, granted_perm) = self.granted_for(&pending.request);
        if !pending.request.allow_downgrade
            && (granted_cap < pending.request.requested_capability
                || granted_perm != pending.request.requested_permissions)
        {
            return Ok(self.reject_outcome(
                now_ms,
                &pending.request,
                RejectReason::CapabilityUnavailable,
                "requested capability unavailable",
            ));
        }
        match self.start_session(&pending.request, granted_cap, granted_perm, false, now_ms) {
            Ok(out) => Ok(out),
            Err(e) => {
                // 随机源失败:申请放回待授权,用户可重试。
                self.pending = Some(pending);
                Err(e)
            }
        }
    }

    /// 被控用户拒绝待授权申请(对方进入冷却期)。
    pub fn reject(&mut self, now_ms: i64) -> Result<HostOutcome> {
        let expired = self.expire_pending(now_ms);
        if !expired.events.is_empty() {
            return Ok(expired);
        }
        let pending = self
            .pending
            .take()
            .ok_or(Error::Arg("no pending request"))?;
        self.reject_cooldown_until.insert(
            pending.request.controller_fingerprint.clone(),
            now_ms.saturating_add(REJECT_COOLDOWN_MS),
        );
        Ok(self.reject_outcome(
            now_ms,
            &pending.request,
            RejectReason::UserRejected,
            "rejected by user",
        ))
    }

    pub(crate) fn expire_pending(&mut self, now_ms: i64) -> HostOutcome {
        let expired = matches!(&self.pending, Some(p) if now_ms >= p.deadline_ms);
        if !expired {
            return HostOutcome::default();
        }
        let pending = self.pending.take().expect("checked above");
        self.push_log(
            now_ms,
            0,
            &pending.request.controller_fingerprint,
            LogKind::RequestExpired,
            format!("request {}", pending.request.request_id),
        );
        HostOutcome {
            send: vec![RemoteMessage::Reject(RemoteReject {
                request_id: pending.request.request_id,
                reason: RejectReason::Timeout,
                message: "request timed out".to_string(),
            })],
            events: vec![HostEvent::RequestExpired {
                request_id: pending.request.request_id,
                peer_fingerprint: pending.request.controller_fingerprint,
            }],
        }
    }

    fn end_active(&mut self, reason: EndReason, now_ms: i64, notify: bool) -> HostOutcome {
        let session = match self.session.take() {
            Some(s) => s,
            None => return HostOutcome::default(),
        };
        let duration_ms = now_ms.saturating_sub(session.info.started_ms).max(0);
        self.push_log(
            now_ms,
            session.info.session_id,
            &session.info.peer_fingerprint,
            LogKind::SessionEnded,
            format!("reason={} duration_ms={duration_ms}", reason.as_str()),
        );
        HostOutcome {
            send: if notify {
                vec![RemoteMessage::End(RemoteEnd {
                    session_id: session.info.session_id,
                    request_id: 0,
                    reason,
                    message: String::new(),
                })]
            } else {
                Vec::new()
            },
            events: vec![HostEvent::SessionEnded {
                session_id: session.info.session_id,
                peer_fingerprint: session.info.peer_fingerprint,
                reason,
                duration_ms,
            }],
        }
    }

    /// 被控一键断开当前会话(无会话时为空 outcome)。
    pub fn end_session(&mut self, now_ms: i64) -> HostOutcome {
        self.end_active(EndReason::UserEnded, now_ms, true)
    }

    /// 全局熔断:取消待授权 + 断开会话。
    pub fn revoke_all(&mut self, now_ms: i64) -> HostOutcome {
        let mut out = HostOutcome::default();
        if let Some(pending) = self.pending.take() {
            self.push_log(
                now_ms,
                0,
                &pending.request.controller_fingerprint,
                LogKind::RequestCancelled,
                format!("request {} revoked", pending.request.request_id),
            );
            out.send.push(RemoteMessage::End(RemoteEnd {
                session_id: 0,
                request_id: pending.request.request_id,
                reason: EndReason::Revoked,
                message: String::new(),
            }));
            out.events.push(HostEvent::RequestCancelled {
                request_id: pending.request.request_id,
                peer_fingerprint: pending.request.controller_fingerprint,
            });
        }
        let mut ended = self.end_active(EndReason::Revoked, now_ms, true);
        out.send.append(&mut ended.send);
        out.events.append(&mut ended.events);
        out
    }

    /// 取消配对时调用:该设备的待授权/会话立即终止。
    pub fn on_peer_unpaired(&mut self, fingerprint: &str, now_ms: i64) -> HostOutcome {
        let mut out = HostOutcome::default();
        let pending_match = matches!(
            &self.pending,
            Some(p) if p.request.controller_fingerprint == fingerprint
        );
        if pending_match {
            let pending = self.pending.take().expect("checked above");
            self.push_log(
                now_ms,
                0,
                fingerprint,
                LogKind::RequestCancelled,
                format!("request {} unpaired", pending.request.request_id),
            );
            out.send.push(RemoteMessage::End(RemoteEnd {
                session_id: 0,
                request_id: pending.request.request_id,
                reason: EndReason::Revoked,
                message: String::new(),
            }));
            out.events.push(HostEvent::RequestCancelled {
                request_id: pending.request.request_id,
                peer_fingerprint: fingerprint.to_string(),
            });
        }
        let session_match = matches!(
            &self.session,
            Some(s) if s.info.peer_fingerprint == fingerprint
        );
        if session_match {
            let mut ended = self.end_active(EndReason::Revoked, now_ms, true);
            out.send.append(&mut ended.send);
            out.events.append(&mut ended.events);
        }
        out
    }

    /// 周期推进:待授权超时、会话空闲超时、冷却表清理。
    /// 调用方至少每秒调一次(或在收到消息前调)。
    pub fn tick(&mut self, now_ms: i64) -> HostOutcome {
        self.reject_cooldown_until.retain(|_, until| now_ms < *until);
        let mut out = self.expire_pending(now_ms);
        if let (Some(idle), Some(session)) = (self.config.idle_timeout_ms, &self.session) {
            if now_ms.saturating_sub(session.last_activity_ms) >= idle {
                let mut ended = self.end_active(EndReason::IdleTimeout, now_ms, true);
                out.send.append(&mut ended.send);
                out.events.append(&mut ended.events);
            }
        }
        out
    }

    fn on_end(&mut self, auth_fp: &str, end: RemoteEnd, now_ms: i64) -> HostOutcome {
        // 会话结束。
        let session_match = matches!(
            &self.session,
            Some(s) if s.info.session_id == end.session_id
                && s.info.peer_fingerprint == auth_fp
                && end.session_id != 0
        );
        if session_match {
            let reason = if end.reason == EndReason::UserEnded {
                EndReason::PeerEnded
            } else {
                end.reason
            };
            return self.end_active(reason, now_ms, false);
        }
        // 取消待授权申请。
        let pending_match = end.session_id == 0
            && matches!(
                &self.pending,
                Some(p) if p.request.request_id == end.request_id
                    && p.request.controller_fingerprint == auth_fp
            );
        if pending_match {
            let pending = self.pending.take().expect("checked above");
            self.push_log(
                now_ms,
                0,
                auth_fp,
                LogKind::RequestCancelled,
                format!("request {}", pending.request.request_id),
            );
            return HostOutcome {
                send: Vec::new(),
                events: vec![HostEvent::RequestCancelled {
                    request_id: pending.request.request_id,
                    peer_fingerprint: auth_fp.to_string(),
                }],
            };
        }
        self.drop_message(now_ms, auth_fp, "end for unknown session/request")
    }

    fn on_keep_alive(
        &mut self,
        auth_fp: &str,
        ka: RemoteKeepAlive,
        now_ms: i64,
    ) -> HostOutcome {
        if let Some(session) = &mut self.session {
            if session.info.session_id == ka.session_id
                && session.info.peer_fingerprint == auth_fp
            {
                session.last_seen_ms = now_ms;
                return HostOutcome::default();
            }
        }
        self.drop_message(now_ms, auth_fp, "keepalive for unknown session")
    }

    fn drop_input(
        &mut self,
        now_ms: i64,
        peer: &str,
        session_id: u64,
        event: &InputEvent,
        reason: &'static str,
    ) -> HostOutcome {
        let summary = event.log_summary();
        self.push_log(
            now_ms,
            session_id,
            peer,
            LogKind::InputDropped,
            format!("{summary} dropped: {reason}"),
        );
        HostOutcome {
            send: Vec::new(),
            events: vec![HostEvent::InputDropped { summary, reason }],
        }
    }

    fn on_input(&mut self, auth_fp: &str, msg: InputEventMsg, now_ms: i64) -> HostOutcome {
        let (capability, permissions, peer) = match &self.session {
            Some(s) if s.info.session_id == msg.session_id
                && s.info.peer_fingerprint == auth_fp =>
            {
                (
                    s.info.capability,
                    s.info.permissions,
                    s.info.peer_fingerprint.clone(),
                )
            }
            _ => {
                return self.drop_input(
                    now_ms,
                    auth_fp,
                    msg.session_id,
                    &msg.event,
                    "no matching session",
                )
            }
        };
        // 序号防重放/过期(指针类与可靠类分开计)。
        let session = self.session.as_ref().expect("checked above");
        let stale = if msg.event.is_pointer_class() {
            msg.seq <= session.last_pointer_seq
        } else {
            msg.seq <= session.last_reliable_seq
        };
        if stale {
            return self.drop_input(now_ms, &peer, msg.session_id, &msg.event, "stale seq");
        }
        if msg.event.requires_input_capability() && !capability.allows_input() {
            return self.drop_input(
                now_ms,
                &peer,
                msg.session_id,
                &msg.event,
                "view-only session",
            );
        }
        if let Some(needed) = msg.event.required_permission() {
            if !permissions.contains(needed) {
                return self.drop_input(
                    now_ms,
                    &peer,
                    msg.session_id,
                    &msg.event,
                    "permission not granted",
                );
            }
        }
        if let Some(display_id) = msg.event.display_id() {
            if !self.config.displays.is_empty()
                && !self.config.displays.iter().any(|d| d.id == display_id)
            {
                return self.drop_input(
                    now_ms,
                    &peer,
                    msg.session_id,
                    &msg.event,
                    "unknown display",
                );
            }
        }
        let session = self.session.as_mut().expect("checked above");
        if msg.event.is_pointer_class() {
            session.last_pointer_seq = msg.seq;
        } else {
            session.last_reliable_seq = msg.seq;
        }
        session.last_activity_ms = now_ms;
        session.last_seen_ms = now_ms;
        self.push_log(
            now_ms,
            msg.session_id,
            &peer,
            LogKind::InputInjected,
            msg.event.log_summary(),
        );
        HostOutcome {
            send: Vec::new(),
            events: vec![HostEvent::Input(msg.event)],
        }
    }

    /// 被控 → 主控回传剪贴板(需会话授予 CLIPBOARD_TO_CONTROLLER)。
    pub fn send_clipboard(
        &mut self,
        format: ClipboardFormat,
        data: Vec<u8>,
        now_ms: i64,
    ) -> Result<RemoteMessage> {
        let event = InputEvent::Clipboard { format, data };
        event.validate()?;
        let session = self
            .session
            .as_mut()
            .ok_or(Error::Arg("no active session"))?;
        if !session
            .info
            .permissions
            .contains(Permissions::CLIPBOARD_TO_CONTROLLER)
        {
            return Err(Error::Arg("clipboard to controller not granted"));
        }
        let seq = session.next_out_seq;
        session.next_out_seq += 1;
        let session_id = session.info.session_id;
        let peer = session.info.peer_fingerprint.clone();
        self.push_log(
            now_ms,
            session_id,
            &peer,
            LogKind::ClipboardSent,
            event.log_summary(),
        );
        Ok(RemoteMessage::Input(InputEventMsg {
            session_id,
            seq,
            event,
        }))
    }
}

// ------------------------------------------------------------ 主控侧

/// 主控端配置。
#[derive(Debug, Clone)]
pub struct ControllerConfig {
    pub fingerprint: String,
    pub name: String,
    /// 鼠标移动/滚轮合并间隔,默认 [`DEFAULT_MOVE_FLUSH_MS`]。
    pub move_flush_ms: i64,
}

impl ControllerConfig {
    pub fn new(fingerprint: &str, name: &str) -> ControllerConfig {
        ControllerConfig {
            fingerprint: fingerprint.to_string(),
            name: name.to_string(),
            move_flush_ms: DEFAULT_MOVE_FLUSH_MS,
        }
    }
}

/// 发起申请的选项。
#[derive(Debug, Clone)]
pub struct RequestOptions {
    pub requested_capability: Capability,
    pub allow_downgrade: bool,
    pub requested_permissions: Permissions,
    pub mode: RequestMode,
    /// 无人值守密码(仅 Unattended 模式必填;只用于算证明,
    /// 不保存、不上线)。
    pub password: Option<String>,
    pub reason: String,
}

impl RequestOptions {
    pub fn interactive(capability: Capability, permissions: Permissions) -> RequestOptions {
        RequestOptions {
            requested_capability: capability,
            allow_downgrade: true,
            requested_permissions: permissions,
            mode: RequestMode::Interactive,
            password: None,
            reason: String::new(),
        }
    }

    pub fn unattended(
        capability: Capability,
        permissions: Permissions,
        password: &str,
    ) -> RequestOptions {
        RequestOptions {
            requested_capability: capability,
            allow_downgrade: true,
            requested_permissions: permissions,
            mode: RequestMode::Unattended,
            password: Some(password.to_string()),
            reason: String::new(),
        }
    }
}

/// 主控侧事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerEvent {
    RequestSent {
        request_id: u64,
        target_fingerprint: String,
    },
    SessionStarted {
        info: SessionInfo,
        displays: Vec<DisplayInfo>,
    },
    RequestRejected {
        reason: RejectReason,
        message: String,
    },
    RequestTimedOut {
        request_id: u64,
    },
    RequestCancelled {
        request_id: u64,
    },
    SessionEnded {
        session_id: u64,
        reason: EndReason,
    },
    /// 被控回传的剪贴板(已校验权限)。
    ClipboardReceived {
        format: ClipboardFormat,
        data: Vec<u8>,
    },
    ClipboardDropped {
        reason: &'static str,
    },
    MessageDropped {
        detail: String,
    },
}

/// 主控侧处理结果:要发送的消息 + 本地事件。
#[derive(Debug, Default)]
pub struct ControllerOutcome {
    pub send: Vec<RemoteMessage>,
    pub events: Vec<ControllerEvent>,
}

struct Waiting {
    request_id: u64,
    target_fingerprint: String,
    requested_capability: Capability,
    requested_permissions: Permissions,
    mode: RequestMode,
    deadline_ms: i64,
}

struct CtrlSession {
    info: SessionInfo,
    displays: Vec<DisplayInfo>,
    idle_timeout_ms: Option<i64>,
    next_seq: u64,
    last_input_ms: i64,
    last_sent_ms: i64,
    last_host_seq: u64,
}

enum CtrlState {
    Idle,
    Waiting(Waiting),
    Active(Box<CtrlSession>),
}

/// 主控端状态机:Idle → Waiting(等授权,60s 超时)→ Active → Idle。
/// 输入发送带鼠标移动/滚轮合并节流:窗口内只保留最新位置,
/// 点击/按键等可靠事件发送前先冲刷挂起的移动,保证落点顺序。
pub struct RemoteController {
    config: ControllerConfig,
    state: CtrlState,
    pending_move: Option<(u16, u32, u32)>,
    pending_wheel: Option<(u16, u32, u32, i32, i32)>,
    last_flush_ms: i64,
    log: MemoryLog,
    log_mirror: Option<Box<dyn FnMut(&LogEntry) + Send>>,
}

impl RemoteController {
    pub fn new(config: ControllerConfig) -> Result<RemoteController> {
        validate_fingerprint(&config.fingerprint)?;
        validate_text(&config.name, MAX_NAME_BYTES, true)?;
        if !(0..=1000).contains(&config.move_flush_ms) {
            return Err(Error::Arg("invalid move flush interval"));
        }
        Ok(RemoteController {
            config,
            state: CtrlState::Idle,
            pending_move: None,
            pending_wheel: None,
            last_flush_ms: 0,
            log: MemoryLog::new(),
            log_mirror: None,
        })
    }

    pub fn set_log_mirror(&mut self, mirror: Box<dyn FnMut(&LogEntry) + Send>) {
        self.log_mirror = Some(mirror);
    }

    pub fn log(&self) -> &MemoryLog {
        &self.log
    }

    pub fn drain_log(&mut self) -> Vec<LogEntry> {
        self.log.drain()
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.state, CtrlState::Idle)
    }

    pub fn is_waiting(&self) -> bool {
        matches!(self.state, CtrlState::Waiting(_))
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, CtrlState::Active(_))
    }

    pub fn session_info(&self) -> Option<SessionInfo> {
        match &self.state {
            CtrlState::Active(s) => Some(s.info.clone()),
            _ => None,
        }
    }

    pub fn displays(&self) -> &[DisplayInfo] {
        match &self.state {
            CtrlState::Active(s) => &s.displays,
            _ => &[],
        }
    }

    fn push_log(
        &mut self,
        ts_ms: i64,
        session_id: u64,
        peer: &str,
        kind: LogKind,
        detail: String,
    ) {
        let entry = LogEntry {
            ts_ms,
            session_id,
            peer_fingerprint: peer.to_string(),
            kind,
            detail,
        };
        self.log.append(&entry);
        if let Some(mirror) = self.log_mirror.as_mut() {
            mirror(&entry);
        }
    }

    /// 发起远控申请。同一时间只允许一个申请/会话。
    pub fn request(
        &mut self,
        target_fingerprint: &str,
        options: RequestOptions,
        now_ms: i64,
    ) -> Result<ControllerOutcome> {
        if !self.is_idle() {
            return Err(Error::Arg("controller busy"));
        }
        validate_fingerprint(target_fingerprint)?;
        if target_fingerprint == self.config.fingerprint {
            return Err(Error::Arg("cannot remote-control self"));
        }
        validate_text(&options.reason, MAX_REASON_BYTES, true)?;
        let request_id = random_u64_nonzero()?;
        let proof = match (options.mode, &options.password) {
            (RequestMode::Unattended, Some(pw)) => {
                if pw.len() < PASSWORD_MIN_BYTES {
                    return Err(Error::Arg("unattended password too short"));
                }
                let verifier = unattended_verifier(target_fingerprint, pw);
                Some(password_proof(
                    &verifier,
                    request_id,
                    &self.config.fingerprint,
                    target_fingerprint,
                    now_ms,
                ))
            }
            (RequestMode::Unattended, None) => {
                return Err(Error::Arg("unattended request needs password"));
            }
            (RequestMode::Interactive, Some(_)) => {
                return Err(Error::Arg("interactive request must not carry password"));
            }
            (RequestMode::Interactive, None) => None,
        };
        let req = RemoteRequest {
            request_id,
            controller_fingerprint: self.config.fingerprint.clone(),
            controller_name: self.config.name.clone(),
            requested_capability: options.requested_capability,
            allow_downgrade: options.allow_downgrade,
            requested_permissions: options.requested_permissions,
            mode: options.mode,
            password_proof: proof,
            created_ms: now_ms,
            reason: options.reason,
        };
        req.validate_via_message()?;
        self.state = CtrlState::Waiting(Waiting {
            request_id,
            target_fingerprint: target_fingerprint.to_string(),
            requested_capability: options.requested_capability,
            requested_permissions: options.requested_permissions,
            mode: options.mode,
            deadline_ms: now_ms.saturating_add(REQUEST_TIMEOUT_MS),
        });
        self.push_log(
            now_ms,
            0,
            target_fingerprint,
            LogKind::RequestSent,
            format!(
                "sent request {request_id} mode={:?} cap={:?}",
                options.mode, options.requested_capability
            ),
        );
        Ok(ControllerOutcome {
            send: vec![RemoteMessage::Request(req)],
            events: vec![ControllerEvent::RequestSent {
                request_id,
                target_fingerprint: target_fingerprint.to_string(),
            }],
        })
    }

    /// 处理被控端消息。`authenticated_fingerprint` 须来自传输层
    /// 认证,且必须等于申请目标,否则丢弃。
    pub fn on_message(
        &mut self,
        authenticated_fingerprint: &str,
        msg: RemoteMessage,
        now_ms: i64,
    ) -> ControllerOutcome {
        match msg {
            RemoteMessage::Accept(a) => self.on_accept(authenticated_fingerprint, a, now_ms),
            RemoteMessage::Reject(r) => self.on_reject(authenticated_fingerprint, r, now_ms),
            RemoteMessage::End(e) => self.on_end(authenticated_fingerprint, e, now_ms),
            RemoteMessage::Input(m) => self.on_input(authenticated_fingerprint, m, now_ms),
            RemoteMessage::KeepAlive(_) => ControllerOutcome::default(),
            RemoteMessage::Request(_) => {
                self.drop_message(now_ms, authenticated_fingerprint, "request at controller")
            }
        }
    }

    fn drop_message(
        &mut self,
        now_ms: i64,
        peer: &str,
        detail: &str,
    ) -> ControllerOutcome {
        self.push_log(now_ms, 0, peer, LogKind::MessageDropped, detail.to_string());
        ControllerOutcome {
            send: Vec::new(),
            events: vec![ControllerEvent::MessageDropped {
                detail: detail.to_string(),
            }],
        }
    }

    fn on_accept(
        &mut self,
        auth_fp: &str,
        accept: RemoteAccept,
        now_ms: i64,
    ) -> ControllerOutcome {
        let waiting = match &self.state {
            CtrlState::Waiting(w)
                if w.target_fingerprint == auth_fp
                    && w.request_id == accept.request_id
                    && accept.host_fingerprint == auth_fp =>
            {
                (w.requested_capability, w.requested_permissions, w.mode)
            }
            _ => return self.drop_message(now_ms, auth_fp, "accept without matching request"),
        };
        let (requested_cap, requested_perm, mode) = waiting;
        // 授予只许降不许升:超授视为对端协议错误,终止并通知。
        if accept.granted_capability > requested_cap
            || !accept.granted_permissions.is_subset_of(requested_perm)
        {
            self.state = CtrlState::Idle;
            self.push_log(
                now_ms,
                accept.session_id,
                auth_fp,
                LogKind::SessionEnded,
                "granted exceeds requested".to_string(),
            );
            return ControllerOutcome {
                send: vec![RemoteMessage::End(RemoteEnd {
                    session_id: accept.session_id,
                    request_id: 0,
                    reason: EndReason::ProtocolError,
                    message: "granted exceeds requested".to_string(),
                })],
                events: vec![ControllerEvent::SessionEnded {
                    session_id: accept.session_id,
                    reason: EndReason::ProtocolError,
                }],
            };
        }
        let info = SessionInfo {
            session_id: accept.session_id,
            peer_fingerprint: auth_fp.to_string(),
            peer_name: accept.host_name.clone(),
            capability: accept.granted_capability,
            permissions: accept.granted_permissions,
            started_ms: now_ms,
            unattended: mode == RequestMode::Unattended,
            safety_code: safety_code(&self.config.fingerprint, auth_fp),
        };
        let displays = accept.displays.clone();
        self.state = CtrlState::Active(Box::new(CtrlSession {
            info: info.clone(),
            displays: displays.clone(),
            idle_timeout_ms: if accept.idle_timeout_ms == 0 {
                None
            } else {
                Some(accept.idle_timeout_ms as i64)
            },
            next_seq: 1,
            last_input_ms: now_ms,
            last_sent_ms: now_ms,
            last_host_seq: 0,
        }));
        self.pending_move = None;
        self.pending_wheel = None;
        self.last_flush_ms = now_ms;
        self.push_log(
            now_ms,
            info.session_id,
            auth_fp,
            LogKind::SessionStarted,
            format!(
                "cap={:?} perm={:#x} displays={}",
                info.capability,
                info.permissions.bits(),
                displays.len()
            ),
        );
        ControllerOutcome {
            send: Vec::new(),
            events: vec![ControllerEvent::SessionStarted { info, displays }],
        }
    }

    fn on_reject(
        &mut self,
        auth_fp: &str,
        reject: RemoteReject,
        now_ms: i64,
    ) -> ControllerOutcome {
        let matches = matches!(
            &self.state,
            CtrlState::Waiting(w) if w.target_fingerprint == auth_fp
                && w.request_id == reject.request_id
        );
        if !matches {
            return self.drop_message(now_ms, auth_fp, "reject without matching request");
        }
        self.state = CtrlState::Idle;
        self.push_log(
            now_ms,
            0,
            auth_fp,
            LogKind::RequestRejected,
            format!("{} {}", reject.reason.as_str(), reject.message),
        );
        ControllerOutcome {
            send: Vec::new(),
            events: vec![ControllerEvent::RequestRejected {
                reason: reject.reason,
                message: reject.message,
            }],
        }
    }

    fn on_end(&mut self, auth_fp: &str, end: RemoteEnd, now_ms: i64) -> ControllerOutcome {
        match &self.state {
            CtrlState::Active(s)
                if s.info.peer_fingerprint == auth_fp
                    && s.info.session_id == end.session_id
                    && end.session_id != 0 =>
            {
                let session_id = s.info.session_id;
                let reason = if end.reason == EndReason::UserEnded {
                    EndReason::PeerEnded
                } else {
                    end.reason
                };
                self.state = CtrlState::Idle;
                self.pending_move = None;
                self.pending_wheel = None;
                self.push_log(
                    now_ms,
                    session_id,
                    auth_fp,
                    LogKind::SessionEnded,
                    format!("reason={}", reason.as_str()),
                );
                ControllerOutcome {
                    send: Vec::new(),
                    events: vec![ControllerEvent::SessionEnded { session_id, reason }],
                }
            }
            CtrlState::Waiting(w)
                if w.target_fingerprint == auth_fp
                    && end.session_id == 0
                    && w.request_id == end.request_id =>
            {
                let request_id = w.request_id;
                self.state = CtrlState::Idle;
                self.push_log(
                    now_ms,
                    0,
                    auth_fp,
                    LogKind::RequestCancelled,
                    format!("request {request_id} cancelled by peer"),
                );
                ControllerOutcome {
                    send: Vec::new(),
                    events: vec![ControllerEvent::RequestCancelled { request_id }],
                }
            }
            _ => self.drop_message(now_ms, auth_fp, "end without matching session/request"),
        }
    }

    fn on_input(
        &mut self,
        auth_fp: &str,
        msg: InputEventMsg,
        now_ms: i64,
    ) -> ControllerOutcome {
        let (permissions, last_host_seq) = match &self.state {
            CtrlState::Active(s)
                if s.info.peer_fingerprint == auth_fp
                    && s.info.session_id == msg.session_id =>
            {
                (s.info.permissions, s.last_host_seq)
            }
            _ => return self.drop_message(now_ms, auth_fp, "input without matching session"),
        };
        // 被控 → 主控只允许剪贴板回传,禁止反向注入。
        let (format, data) = match msg.event {
            InputEvent::Clipboard { format, data } => (format, data),
            other => {
                return self.drop_message(
                    now_ms,
                    auth_fp,
                    &format!("host sent non-clipboard input {}", other.kind_name()),
                )
            }
        };
        if msg.seq <= last_host_seq {
            return ControllerOutcome {
                send: Vec::new(),
                events: vec![ControllerEvent::ClipboardDropped {
                    reason: "stale seq",
                }],
            };
        }
        if !permissions.contains(Permissions::CLIPBOARD_TO_CONTROLLER) {
            self.push_log(
                now_ms,
                msg.session_id,
                auth_fp,
                LogKind::InputDropped,
                format!("clipboard {} {}B dropped: permission", format.as_str(), data.len()),
            );
            return ControllerOutcome {
                send: Vec::new(),
                events: vec![ControllerEvent::ClipboardDropped {
                    reason: "permission not granted",
                }],
            };
        }
        if let CtrlState::Active(s) = &mut self.state {
            s.last_host_seq = msg.seq;
        }
        self.push_log(
            now_ms,
            msg.session_id,
            auth_fp,
            LogKind::InputInjected,
            format!("clipboard {} {}B received", format.as_str(), data.len()),
        );
        ControllerOutcome {
            send: Vec::new(),
            events: vec![ControllerEvent::ClipboardReceived { format, data }],
        }
    }

    fn make_input(&mut self, event: InputEvent, now_ms: i64) -> RemoteMessage {
        let session = match &mut self.state {
            CtrlState::Active(s) => s,
            _ => unreachable!("make_input only in active session"),
        };
        let seq = session.next_seq;
        session.next_seq += 1;
        session.last_input_ms = now_ms;
        session.last_sent_ms = now_ms;
        RemoteMessage::Input(InputEventMsg {
            session_id: session.info.session_id,
            seq,
            event,
        })
    }

    /// 冲刷挂起的移动/滚轮(合并后至多两条,移动在前)。
    pub fn flush_input(&mut self, now_ms: i64) -> ControllerOutcome {
        let mut out = ControllerOutcome::default();
        if !self.is_active() {
            self.pending_move = None;
            self.pending_wheel = None;
            return out;
        }
        if let Some((display_id, x, y)) = self.pending_move.take() {
            let msg = self.make_input(
                InputEvent::MouseMove { display_id, x, y },
                now_ms,
            );
            out.send.push(msg);
        }
        if let Some((display_id, x, y, dx, dy)) = self.pending_wheel.take() {
            if dx != 0 || dy != 0 {
                let msg = self.make_input(
                    InputEvent::Wheel {
                        display_id,
                        x,
                        y,
                        delta_x_milli: dx,
                        delta_y_milli: dy,
                    },
                    now_ms,
                );
                out.send.push(msg);
            }
        }
        if !out.send.is_empty() {
            self.last_flush_ms = now_ms;
        }
        out
    }

    /// 发送输入事件。移动/滚轮按窗口合并节流(可能暂不产出
    /// 消息,由 [`RemoteController::tick`] / `flush_input` 冲刷);
    /// 其余事件先冲刷挂起移动再立即发送。超出授予能力/权限
    /// 的事件本地直接报 Arg,不上线。
    pub fn send_input(
        &mut self,
        event: InputEvent,
        now_ms: i64,
    ) -> Result<ControllerOutcome> {
        event.validate()?;
        let (capability, permissions, displays) = match &self.state {
            CtrlState::Active(s) => (s.info.capability, s.info.permissions, s.displays.clone()),
            _ => return Err(Error::Arg("no active session")),
        };
        if event.requires_input_capability() && !capability.allows_input() {
            return Err(Error::Arg("view-only session cannot send input"));
        }
        if let Some(needed) = event.required_permission() {
            if !permissions.contains(needed) {
                return Err(Error::Arg("permission not granted"));
            }
        }
        if let Some(display_id) = event.display_id() {
            if !displays.is_empty() && !displays.iter().any(|d| d.id == display_id) {
                return Err(Error::Arg("unknown display"));
            }
        }
        match event {
            InputEvent::MouseMove { display_id, x, y } => {
                self.pending_move = Some((display_id, x, y));
                if now_ms.saturating_sub(self.last_flush_ms) >= self.config.move_flush_ms {
                    Ok(self.flush_input(now_ms))
                } else {
                    Ok(ControllerOutcome::default())
                }
            }
            InputEvent::Wheel {
                display_id,
                x,
                y,
                delta_x_milli,
                delta_y_milli,
            } => {
                match &mut self.pending_wheel {
                    Some((d, px, py, dx, dy)) if *d == display_id => {
                        *px = x;
                        *py = y;
                        *dx = (*dx + delta_x_milli).clamp(-100_000, 100_000);
                        *dy = (*dy + delta_y_milli).clamp(-100_000, 100_000);
                    }
                    _ => {
                        self.pending_wheel =
                            Some((display_id, x, y, delta_x_milli, delta_y_milli));
                    }
                }
                if now_ms.saturating_sub(self.last_flush_ms) >= self.config.move_flush_ms {
                    Ok(self.flush_input(now_ms))
                } else {
                    Ok(ControllerOutcome::default())
                }
            }
            other => {
                let mut out = self.flush_input(now_ms);
                let msg = self.make_input(other, now_ms);
                out.send.push(msg);
                Ok(out)
            }
        }
    }

    /// 主动结束:会话中发 End,等待中发取消,空闲为空 outcome。
    pub fn end(&mut self, now_ms: i64) -> ControllerOutcome {
        match std::mem::replace(&mut self.state, CtrlState::Idle) {
            CtrlState::Idle => ControllerOutcome::default(),
            CtrlState::Waiting(w) => {
                self.push_log(
                    now_ms,
                    0,
                    &w.target_fingerprint,
                    LogKind::RequestCancelled,
                    format!("request {} cancelled", w.request_id),
                );
                ControllerOutcome {
                    send: vec![RemoteMessage::End(RemoteEnd {
                        session_id: 0,
                        request_id: w.request_id,
                        reason: EndReason::UserEnded,
                        message: String::new(),
                    })],
                    events: vec![ControllerEvent::RequestCancelled {
                        request_id: w.request_id,
                    }],
                }
            }
            CtrlState::Active(s) => {
                self.pending_move = None;
                self.pending_wheel = None;
                self.push_log(
                    now_ms,
                    s.info.session_id,
                    &s.info.peer_fingerprint,
                    LogKind::SessionEnded,
                    "reason=user_ended".to_string(),
                );
                ControllerOutcome {
                    send: vec![RemoteMessage::End(RemoteEnd {
                        session_id: s.info.session_id,
                        request_id: 0,
                        reason: EndReason::UserEnded,
                        message: String::new(),
                    })],
                    events: vec![ControllerEvent::SessionEnded {
                        session_id: s.info.session_id,
                        reason: EndReason::UserEnded,
                    }],
                }
            }
        }
    }

    /// 周期推进:等待超时(60s)、移动/滚轮冲刷、空闲超时、
    /// KeepAlive。调用方至少每帧/每秒调一次。
    pub fn tick(&mut self, now_ms: i64) -> ControllerOutcome {
        match &self.state {
            CtrlState::Idle => ControllerOutcome::default(),
            CtrlState::Waiting(w) => {
                if now_ms < w.deadline_ms {
                    return ControllerOutcome::default();
                }
                let request_id = w.request_id;
                let target = w.target_fingerprint.clone();
                self.state = CtrlState::Idle;
                self.push_log(
                    now_ms,
                    0,
                    &target,
                    LogKind::RequestExpired,
                    format!("request {request_id} timed out"),
                );
                ControllerOutcome {
                    send: vec![RemoteMessage::End(RemoteEnd {
                        session_id: 0,
                        request_id,
                        reason: EndReason::UserEnded,
                        message: "request timed out".to_string(),
                    })],
                    events: vec![ControllerEvent::RequestTimedOut { request_id }],
                }
            }
            CtrlState::Active(_) => {
                let mut out = ControllerOutcome::default();
                if now_ms.saturating_sub(self.last_flush_ms) >= self.config.move_flush_ms {
                    let mut flushed = self.flush_input(now_ms);
                    out.send.append(&mut flushed.send);
                }
                let (idle_timeout, last_input, last_sent, session_id, peer) =
                    match &self.state {
                        CtrlState::Active(s) => (
                            s.idle_timeout_ms,
                            s.last_input_ms,
                            s.last_sent_ms,
                            s.info.session_id,
                            s.info.peer_fingerprint.clone(),
                        ),
                        _ => unreachable!("checked active"),
                    };
                if let Some(idle) = idle_timeout {
                    if now_ms.saturating_sub(last_input) >= idle {
                        self.state = CtrlState::Idle;
                        self.pending_move = None;
                        self.pending_wheel = None;
                        self.push_log(
                            now_ms,
                            session_id,
                            &peer,
                            LogKind::SessionEnded,
                            "reason=idle_timeout".to_string(),
                        );
                        out.send.push(RemoteMessage::End(RemoteEnd {
                            session_id,
                            request_id: 0,
                            reason: EndReason::IdleTimeout,
                            message: String::new(),
                        }));
                        out.events.push(ControllerEvent::SessionEnded {
                            session_id,
                            reason: EndReason::IdleTimeout,
                        });
                        return out;
                    }
                }
                if now_ms.saturating_sub(last_sent) >= KEEPALIVE_INTERVAL_MS {
                    if let CtrlState::Active(s) = &mut self.state {
                        s.last_sent_ms = now_ms;
                    }
                    out.send.push(RemoteMessage::KeepAlive(RemoteKeepAlive {
                        session_id,
                    }));
                }
                out
            }
        }
    }
}

impl RemoteRequest {
    fn validate_via_message(&self) -> Result<()> {
        RemoteMessage::Request(self.clone()).validate()
    }
}

// ------------------------------------------------------------ 测试

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(c: char) -> String {
        std::iter::repeat(c).take(64).collect()
    }

    fn host_fp() -> String {
        fp('a')
    }
    fn ctrl_fp() -> String {
        fp('b')
    }

    fn make_host(capability: Capability, permissions: Permissions) -> RemoteHost {
        let mut cfg = HostConfig::new(&host_fp(), "桌面机", capability);
        cfg.allowed_permissions = permissions;
        cfg.displays = vec![
            DisplayInfo {
                id: 0,
                width_px: 2560,
                height_px: 1440,
                scale_milli: 1000,
                primary: true,
            },
            DisplayInfo {
                id: 1,
                width_px: 1920,
                height_px: 1080,
                scale_milli: 1250,
                primary: false,
            },
        ];
        let paired: HashSet<String> = [ctrl_fp()].into_iter().collect();
        RemoteHost::new(cfg, Box::new(paired)).unwrap()
    }

    fn make_controller() -> RemoteController {
        RemoteController::new(ControllerConfig::new(&ctrl_fp(), "手机")).unwrap()
    }

    /// 经编解码往返模拟上线传输。
    fn wire(msg: &RemoteMessage) -> RemoteMessage {
        RemoteMessage::decode(&msg.encode().unwrap()).unwrap()
    }

    fn deliver_host(
        host: &mut RemoteHost,
        from: &str,
        msgs: &[RemoteMessage],
        now: i64,
    ) -> HostOutcome {
        let mut out = HostOutcome::default();
        for m in msgs {
            let mut o = host.on_message(from, wire(m), now);
            out.send.append(&mut o.send);
            out.events.append(&mut o.events);
        }
        out
    }

    fn deliver_ctrl(
        ctrl: &mut RemoteController,
        from: &str,
        msgs: &[RemoteMessage],
        now: i64,
    ) -> ControllerOutcome {
        let mut out = ControllerOutcome::default();
        for m in msgs {
            let mut o = ctrl.on_message(from, wire(m), now);
            out.send.append(&mut o.send);
            out.events.append(&mut o.events);
        }
        out
    }

    /// 交互授权全流程建会话,返回 (host, controller)。
    fn established(
        host_cap: Capability,
        host_perm: Permissions,
        req_cap: Capability,
        req_perm: Permissions,
    ) -> (RemoteHost, RemoteController) {
        let mut host = make_host(host_cap, host_perm);
        let mut ctrl = make_controller();
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::interactive(req_cap, req_perm),
                1_000,
            )
            .unwrap();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 1_100);
        assert!(matches!(out.events[0], HostEvent::RequestReceived(_)));
        let out = host.accept(1_200).unwrap();
        let out = deliver_ctrl(&mut ctrl, &host_fp(), &out.send, 1_300);
        assert!(matches!(
            out.events[0],
            ControllerEvent::SessionStarted { .. }
        ));
        (host, ctrl)
    }

    #[test]
    fn codec_roundtrip_all_messages() {
        let msgs = vec![
            RemoteMessage::Request(RemoteRequest {
                request_id: 42,
                controller_fingerprint: ctrl_fp(),
                controller_name: "手机".into(),
                requested_capability: Capability::FullControl,
                allow_downgrade: true,
                requested_permissions: Permissions::all(),
                mode: RequestMode::Unattended,
                password_proof: Some([7u8; 32]),
                created_ms: 1_700_000_000_000,
                reason: "帮我看一下".into(),
            }),
            RemoteMessage::Accept(RemoteAccept {
                request_id: 42,
                session_id: 99,
                host_fingerprint: host_fp(),
                host_name: "桌面机".into(),
                granted_capability: Capability::Accessibility,
                granted_permissions: Permissions::ANNOTATE | Permissions::FILE_DROP,
                displays: vec![DisplayInfo {
                    id: 0,
                    width_px: 1920,
                    height_px: 1080,
                    scale_milli: 1500,
                    primary: true,
                }],
                idle_timeout_ms: 600_000,
            }),
            RemoteMessage::Reject(RemoteReject {
                request_id: 42,
                reason: RejectReason::UserRejected,
                message: "现在不方便".into(),
            }),
            RemoteMessage::End(RemoteEnd {
                session_id: 99,
                request_id: 0,
                reason: EndReason::UserEnded,
                message: String::new(),
            }),
            RemoteMessage::KeepAlive(RemoteKeepAlive { session_id: 99 }),
        ];
        for m in &msgs {
            assert_eq!(&wire(m), m);
        }
        let events = vec![
            InputEvent::MouseMove {
                display_id: 1,
                x: 500_000,
                y: NORM_MAX,
            },
            InputEvent::MouseButton {
                display_id: 0,
                x: 0,
                y: 0,
                button: MouseButton::Right,
                pressed: true,
                click_count: 2,
            },
            InputEvent::Wheel {
                display_id: 0,
                x: 1,
                y: 2,
                delta_x_milli: -1500,
                delta_y_milli: 3000,
            },
            InputEvent::Key {
                code: (0x07 << 16) | 0x04,
                pressed: true,
                modifiers: Modifiers::CTRL | Modifiers::SHIFT,
            },
            InputEvent::TextInput {
                text: "你好 world".into(),
            },
            InputEvent::Clipboard {
                format: ClipboardFormat::Text,
                data: "secret-clip".into(),
            },
            InputEvent::FileDrag {
                phase: DragPhase::Drop,
                display_id: 0,
                x: 10,
                y: 20,
                file_count: 3,
                total_bytes: 123_456,
            },
            InputEvent::Annotation {
                kind: AnnotationKind::DrawPoint,
                display_id: 0,
                x: 10,
                y: 20,
                color_rgba: 0xff00_00ff,
            },
        ];
        for (i, ev) in events.into_iter().enumerate() {
            let m = RemoteMessage::Input(InputEventMsg {
                session_id: 99,
                seq: i as u64 + 1,
                event: ev,
            });
            assert_eq!(wire(&m), m);
        }
    }

    #[test]
    fn codec_rejects_malformed() {
        let good = RemoteMessage::KeepAlive(RemoteKeepAlive { session_id: 5 })
            .encode()
            .unwrap();
        // 截断 / 尾随 / 长度头不符
        assert!(RemoteMessage::decode(&good[..good.len() - 1]).is_err());
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(RemoteMessage::decode(&trailing).is_err());
        // 版本不支持
        let mut bad = good.clone();
        bad[0] = 2;
        assert!(RemoteMessage::decode(&bad).is_err());
        // 未知种类
        let mut bad = good.clone();
        bad[1] = 99;
        assert!(RemoteMessage::decode(&bad).is_err());
        // 长度头超上限
        let mut bad = good.clone();
        bad[2..6].copy_from_slice(&((MAX_PAYLOAD as u32 + 1).to_le_bytes()));
        assert!(RemoteMessage::decode(&bad).is_err());
        // session_id = 0 非法
        let mut bad = good.clone();
        bad[6..14].copy_from_slice(&0u64.to_le_bytes());
        assert!(RemoteMessage::decode(&bad).is_err());

        // 未知能力枚举 / 保留权限位 / 布尔字节非法
        let req = RemoteMessage::Request(RemoteRequest {
            request_id: 1,
            controller_fingerprint: ctrl_fp(),
            controller_name: "x".into(),
            requested_capability: Capability::FullControl,
            allow_downgrade: true,
            requested_permissions: Permissions::ANNOTATE,
            mode: RequestMode::Interactive,
            password_proof: None,
            created_ms: 0,
            reason: String::new(),
        })
        .encode()
        .unwrap();
        // payload 布局:6 头 +8 id +2+64 fp +2+1 name = 83 为能力字节
        let mut bad = req.clone();
        bad[83] = 9;
        assert!(RemoteMessage::decode(&bad).is_err());
        let mut bad = req.clone();
        bad[84] = 2; // allow_downgrade 布尔
        assert!(RemoteMessage::decode(&bad).is_err());
        let mut bad = req.clone();
        bad[85] = 0b1000_0000; // 权限保留位
        assert!(RemoteMessage::decode(&bad).is_err());
        // 指纹非 hex
        let mut bad = req;
        bad[16] = b'z';
        assert!(RemoteMessage::decode(&bad).is_err());

        // 坐标越界(编码侧与解码侧都拒)
        let ev = RemoteMessage::Input(InputEventMsg {
            session_id: 1,
            seq: 1,
            event: InputEvent::MouseMove {
                display_id: 0,
                x: NORM_MAX + 1,
                y: 0,
            },
        });
        assert!(ev.encode().is_err());
        // 交互申请携带密码证明:编码拒
        let req = RemoteMessage::Request(RemoteRequest {
            request_id: 1,
            controller_fingerprint: ctrl_fp(),
            controller_name: "x".into(),
            requested_capability: Capability::ViewOnly,
            allow_downgrade: true,
            requested_permissions: Permissions::NONE,
            mode: RequestMode::Interactive,
            password_proof: Some([1u8; 32]),
            created_ms: 0,
            reason: String::new(),
        });
        assert!(req.encode().is_err());
    }

    #[test]
    fn interactive_full_flow_and_log() {
        let (mut host, mut ctrl) = established(
            Capability::FullControl,
            Permissions::all(),
            Capability::FullControl,
            Permissions::all(),
        );
        // 常驻指示存在且信息正确
        let ind = host.indicator().expect("indicator while active");
        assert_eq!(ind.session.peer_fingerprint, ctrl_fp());
        assert_eq!(ind.session.capability, Capability::FullControl);
        assert!(!ind.session.unattended);
        assert_eq!(ctrl.displays().len(), 2);

        // 输入注入:移动 + 点击 + 剪贴板
        let out = ctrl
            .send_input(
                InputEvent::MouseMove {
                    display_id: 1,
                    x: 250_000,
                    y: 750_000,
                },
                2_000,
            )
            .unwrap();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 2_010);
        assert!(matches!(out.events[0], HostEvent::Input(_)));
        let out = ctrl
            .send_input(
                InputEvent::Clipboard {
                    format: ClipboardFormat::Text,
                    data: b"top-secret".to_vec(),
                },
                2_100,
            )
            .unwrap();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 2_110);
        assert!(matches!(out.events[0], HostEvent::Input(_)));

        // 被控一键断开
        let out = host.end_session(3_000);
        assert!(host.indicator().is_none());
        let out = deliver_ctrl(&mut ctrl, &host_fp(), &out.send, 3_010);
        assert!(matches!(
            out.events[0],
            ControllerEvent::SessionEnded {
                reason: EndReason::PeerEnded,
                ..
            }
        ));
        assert!(ctrl.is_idle());

        // 日志:全量且不含剪贴板内容
        let json = host.log().export_json_lines();
        assert!(json.contains("session_started"));
        assert!(json.contains("input_injected"));
        assert!(json.contains("session_ended"));
        assert!(!json.contains("top-secret"));
        assert!(host.log().export_text_lines().contains("mouse_move"));
        let drained = host.drain_log();
        assert!(!drained.is_empty());
        assert!(host.log().is_empty());
    }

    #[test]
    fn unpaired_and_fingerprint_mismatch_rejected() {
        let mut host = make_host(Capability::FullControl, Permissions::all());
        let stranger = fp('c');
        let mut ctrl = RemoteController::new(ControllerConfig::new(&stranger, "陌生人"))
            .unwrap();
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::NONE),
                1_000,
            )
            .unwrap();
        let out = deliver_host(&mut host, &stranger, &out.send, 1_100);
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::NotPaired,
                ..
            })
        ));
        assert!(host.pending_request().is_none());

        // 已配对设备自报他人指纹:认证指纹与自报不一致
        let mut ctrl2 = make_controller();
        let out = ctrl2
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::NONE),
                2_000,
            )
            .unwrap();
        // 传输层认证为陌生人,消息内自报已配对的 ctrl
        let out = deliver_host(&mut host, &stranger, &out.send, 2_100);
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::FingerprintMismatch,
                ..
            })
        ));
        assert!(host.pending_request().is_none());
    }

    #[test]
    fn pending_replay_busy_and_user_reject_cooldown() {
        let mut host = make_host(Capability::FullControl, Permissions::all());
        let mut ctrl = make_controller();
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::ANNOTATE),
                1_000,
            )
            .unwrap();
        let req_msg = out.send[0].clone();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 1_100);
        assert!(matches!(out.events[0], HostEvent::RequestReceived(_)));
        // 订阅回放:晚到的 UI 能拿到待授权申请与安全码
        let pending = host.pending_request().expect("pending replay");
        assert_eq!(pending.request.controller_name, "手机");
        assert_eq!(pending.safety_code.len(), 6);
        assert_eq!(pending.deadline_ms, 1_100 + REQUEST_TIMEOUT_MS);
        // 同一申请重发:回放事件,不重复登记
        let out = deliver_host(&mut host, &ctrl_fp(), &[req_msg], 1_200);
        assert!(matches!(out.events[0], HostEvent::RequestReceived(_)));
        assert!(out.send.is_empty());

        // 用户拒绝 → 主控收到 UserRejected,冷却期内再申请被限流
        let out = host.reject(1_300).unwrap();
        let out = deliver_ctrl(&mut ctrl, &host_fp(), &out.send, 1_400);
        assert!(matches!(
            out.events[0],
            ControllerEvent::RequestRejected {
                reason: RejectReason::UserRejected,
                ..
            }
        ));
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::NONE),
                2_000,
            )
            .unwrap();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 2_100);
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::RateLimited,
                ..
            })
        ));
        // 冷却过后可再申请
        let _ = deliver_ctrl(&mut ctrl, &host_fp(), &out.send, 2_200);
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::NONE),
                1_300 + REJECT_COOLDOWN_MS + 1,
            )
            .unwrap();
        let out = deliver_host(
            &mut host,
            &ctrl_fp(),
            &out.send,
            1_300 + REJECT_COOLDOWN_MS + 100,
        );
        assert!(matches!(out.events[0], HostEvent::RequestReceived(_)));
    }

    #[test]
    fn request_timeout_both_sides() {
        // 被控侧:60s 未授权自动拒绝
        let mut host = make_host(Capability::FullControl, Permissions::all());
        let mut ctrl = make_controller();
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::NONE),
                0,
            )
            .unwrap();
        let _ = deliver_host(&mut host, &ctrl_fp(), &out.send, 0);
        let out = host.tick(REQUEST_TIMEOUT_MS);
        assert!(matches!(out.events[0], HostEvent::RequestExpired { .. }));
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::Timeout,
                ..
            })
        ));
        assert!(host.pending_request().is_none());
        assert!(host.accept(REQUEST_TIMEOUT_MS + 1).is_err());

        // 主控侧:60s 无响应自动超时并发送取消
        let mut ctrl2 = make_controller();
        let _ = ctrl2
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::NONE),
                0,
            )
            .unwrap();
        let out = ctrl2.tick(REQUEST_TIMEOUT_MS);
        assert!(matches!(
            out.events[0],
            ControllerEvent::RequestTimedOut { .. }
        ));
        assert!(ctrl2.is_idle());
    }

    #[test]
    fn view_only_downgrade_blocks_input_allows_annotation() {
        // iOS 被控:申请 FullControl 降级 ViewOnly
        let (mut host, mut ctrl) = established(
            Capability::ViewOnly,
            Permissions::ANNOTATE,
            Capability::FullControl,
            Permissions::all(),
        );
        assert_eq!(
            host.session_info().unwrap().capability,
            Capability::ViewOnly
        );
        // 主控本地就拦键鼠
        assert!(ctrl
            .send_input(
                InputEvent::Key {
                    code: (0x07 << 16) | 0x04,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
                2_000,
            )
            .is_err());
        // 标注放行
        let out = ctrl
            .send_input(
                InputEvent::Annotation {
                    kind: AnnotationKind::Pointer,
                    display_id: 0,
                    x: 500_000,
                    y: 500_000,
                    color_rgba: 0xffff_0000,
                },
                2_100,
            )
            .unwrap();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 2_110);
        assert!(matches!(out.events[0], HostEvent::Input(_)));
        // 恶意主控绕过本地校验直发注入:被控侧丢弃并记日志
        let session_id = host.session_info().unwrap().session_id;
        let evil = RemoteMessage::Input(InputEventMsg {
            session_id,
            seq: 100,
            event: InputEvent::MouseButton {
                display_id: 0,
                x: 1,
                y: 1,
                button: MouseButton::Left,
                pressed: true,
                click_count: 1,
            },
        });
        let out = deliver_host(&mut host, &ctrl_fp(), &[evil], 2_200);
        assert!(matches!(
            out.events[0],
            HostEvent::InputDropped {
                reason: "view-only session",
                ..
            }
        ));

        // allow_downgrade=false 时直接拒绝
        let mut host2 = make_host(Capability::ViewOnly, Permissions::ANNOTATE);
        let mut ctrl2 = make_controller();
        let mut opts =
            RequestOptions::interactive(Capability::FullControl, Permissions::NONE);
        opts.allow_downgrade = false;
        let out = ctrl2.request(&host_fp(), opts, 0).unwrap();
        let out = deliver_host(&mut host2, &ctrl_fp(), &out.send, 10);
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::CapabilityUnavailable,
                ..
            })
        ));
    }

    #[test]
    fn unattended_password_flow() {
        let mut host = make_host(Capability::FullControl, Permissions::all());
        // 未开启:拒绝
        let mut ctrl = make_controller();
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::unattended(
                    Capability::FullControl,
                    Permissions::ANNOTATE,
                    "correct-horse",
                ),
                1_000,
            )
            .unwrap();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 1_100);
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::UnattendedDisabled,
                ..
            })
        ));
        let _ = deliver_ctrl(&mut ctrl, &host_fp(), &out.send, 1_200);

        // 开启并设密码后:正确密码免弹窗建会话,指示仍常驻
        host.set_unattended_password(Some("correct-horse")).unwrap();
        assert_eq!(host.unattended_status(), (true, true));
        assert!(host.set_unattended_password(Some("short")).is_err());
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::unattended(
                    Capability::FullControl,
                    Permissions::ANNOTATE,
                    "correct-horse",
                ),
                2_000,
            )
            .unwrap();
        let req_msg = out.send[0].clone();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 2_100);
        assert!(matches!(out.events[0], HostEvent::SessionStarted(_)));
        assert!(host.indicator().unwrap().session.unattended);
        let _ = deliver_ctrl(&mut ctrl, &host_fp(), &out.send, 2_200);
        assert!(ctrl.is_active());

        // 同一证明重放(会话结束后):拒绝
        let _ = host.end_session(3_000);
        let out = deliver_host(&mut host, &ctrl_fp(), &[req_msg], 3_100);
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::ProtocolError,
                ..
            })
        ));

        // 错误密码计数并锁定
        let mut ctrl2 = make_controller();
        for i in 0..PASSWORD_MAX_FAILURES {
            let now = 10_000 + i as i64 * 1_000;
            let out = ctrl2
                .request(
                    &host_fp(),
                    RequestOptions::unattended(
                        Capability::FullControl,
                        Permissions::NONE,
                        "wrong-password",
                    ),
                    now,
                )
                .unwrap();
            let out = deliver_host(&mut host, &ctrl_fp(), &out.send, now + 10);
            assert!(matches!(
                out.send[0],
                RemoteMessage::Reject(RemoteReject {
                    reason: RejectReason::PasswordIncorrect,
                    ..
                })
            ));
            let _ = deliver_ctrl(&mut ctrl2, &host_fp(), &out.send, now + 20);
        }
        // 锁定后即使密码正确也限流
        let out = ctrl2
            .request(
                &host_fp(),
                RequestOptions::unattended(
                    Capability::FullControl,
                    Permissions::NONE,
                    "correct-horse",
                ),
                20_000,
            )
            .unwrap();
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, 20_010);
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::RateLimited,
                ..
            })
        ));
        assert!(host
            .log()
            .entries()
            .iter()
            .any(|e| e.kind == LogKind::PasswordFailed));
    }

    #[test]
    fn unattended_stale_proof_rejected() {
        let mut host = make_host(Capability::FullControl, Permissions::all());
        host.set_unattended_password(Some("correct-horse")).unwrap();
        let mut ctrl = make_controller();
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::unattended(
                    Capability::FullControl,
                    Permissions::NONE,
                    "correct-horse",
                ),
                0,
            )
            .unwrap();
        // 到达时已超过新鲜度窗口
        let out = deliver_host(
            &mut host,
            &ctrl_fp(),
            &out.send,
            UNATTENDED_FRESHNESS_MS + 1,
        );
        assert!(matches!(
            out.send[0],
            RemoteMessage::Reject(RemoteReject {
                reason: RejectReason::ProtocolError,
                ..
            })
        ));
    }

    #[test]
    fn idle_timeout_ends_session() {
        let mut cfg = HostConfig::new(&host_fp(), "桌面机", Capability::FullControl);
        cfg.allowed_permissions = Permissions::all();
        cfg.idle_timeout_ms = Some(10_000);
        let paired: HashSet<String> = [ctrl_fp()].into_iter().collect();
        let mut host = RemoteHost::new(cfg, Box::new(paired)).unwrap();
        let mut ctrl = make_controller();
        let out = ctrl
            .request(
                &host_fp(),
                RequestOptions::interactive(Capability::FullControl, Permissions::NONE),
                0,
            )
            .unwrap();
        let _ = deliver_host(&mut host, &ctrl_fp(), &out.send, 0);
        let out = host.accept(0).unwrap();
        let _ = deliver_ctrl(&mut ctrl, &host_fp(), &out.send, 0);
        // KeepAlive 不刷新空闲
        let session_id = host.session_info().unwrap().session_id;
        let ka = RemoteMessage::KeepAlive(RemoteKeepAlive { session_id });
        let _ = deliver_host(&mut host, &ctrl_fp(), &[ka], 9_000);
        let out = host.tick(10_000);
        assert!(matches!(
            out.events[0],
            HostEvent::SessionEnded {
                reason: EndReason::IdleTimeout,
                ..
            }
        ));
        assert!(host.indicator().is_none());
    }

    #[test]
    fn controller_move_coalescing_and_ordering() {
        let (mut host, mut ctrl) = established(
            Capability::FullControl,
            Permissions::all(),
            Capability::FullControl,
            Permissions::all(),
        );
        // 窗口内多次移动只保留最新
        let t = 10_000;
        let mut sent = Vec::new();
        for i in 0..5 {
            let out = ctrl
                .send_input(
                    InputEvent::MouseMove {
                        display_id: 0,
                        x: i * 1000,
                        y: i * 1000,
                    },
                    t + i as i64,
                )
                .unwrap();
            sent.extend(out.send);
        }
        // 首次移动因距上次冲刷已久立即发出,其余合并
        let out = ctrl.tick(t + DEFAULT_MOVE_FLUSH_MS + 10);
        sent.extend(out.send);
        let moves: Vec<_> = sent
            .iter()
            .filter(|m| {
                matches!(
                    m,
                    RemoteMessage::Input(InputEventMsg {
                        event: InputEvent::MouseMove { .. },
                        ..
                    })
                )
            })
            .collect();
        assert_eq!(moves.len(), 2);
        if let RemoteMessage::Input(m) = moves[1] {
            assert!(matches!(
                m.event,
                InputEvent::MouseMove { x: 4000, y: 4000, .. }
            ));
        }
        // 点击前先冲刷挂起移动,seq 单调
        let _ = ctrl
            .send_input(
                InputEvent::MouseMove {
                    display_id: 0,
                    x: 111,
                    y: 222,
                },
                t + 30,
            )
            .unwrap();
        let out = ctrl
            .send_input(
                InputEvent::MouseButton {
                    display_id: 0,
                    x: 111,
                    y: 222,
                    button: MouseButton::Left,
                    pressed: true,
                    click_count: 1,
                },
                t + 31,
            )
            .unwrap();
        assert_eq!(out.send.len(), 2);
        assert!(matches!(
            out.send[0],
            RemoteMessage::Input(InputEventMsg {
                event: InputEvent::MouseMove { .. },
                ..
            })
        ));
        let seqs: Vec<u64> = out
            .send
            .iter()
            .map(|m| match m {
                RemoteMessage::Input(m) => m.seq,
                _ => 0,
            })
            .collect();
        assert!(seqs[0] < seqs[1]);
        let out = deliver_host(&mut host, &ctrl_fp(), &out.send, t + 40);
        assert_eq!(out.events.len(), 2);
    }

    #[test]
    fn permissions_intersection_and_clipboard_direction() {
        // 被控只允许标注:申请全权限被交集收紧
        let (mut host, mut ctrl) = established(
            Capability::FullControl,
            Permissions::ANNOTATE,
            Capability::FullControl,
            Permissions::all(),
        );
        assert_eq!(
            host.session_info().unwrap().permissions,
            Permissions::ANNOTATE
        );
        // 主控本地拦剪贴板;直发也被被控丢弃
        assert!(ctrl
            .send_input(
                InputEvent::Clipboard {
                    format: ClipboardFormat::Text,
                    data: b"x".to_vec(),
                },
                2_000,
            )
            .is_err());
        let session_id = host.session_info().unwrap().session_id;
        let evil = RemoteMessage::Input(InputEventMsg {
            session_id,
            seq: 50,
            event: InputEvent::Clipboard {
                format: ClipboardFormat::Text,
                data: b"x".to_vec(),
            },
        });
        let out = deliver_host(&mut host, &ctrl_fp(), &[evil], 2_100);
        assert!(matches!(
            out.events[0],
            HostEvent::InputDropped {
                reason: "permission not granted",
                ..
            }
        ));
        // 被控回传剪贴板同样被权限拦
        assert!(host
            .send_clipboard(ClipboardFormat::Text, b"y".to_vec(), 2_200)
            .is_err());

        // 授予回传权限时通路正常,且主控拒收反向注入
        let (mut host, mut ctrl) = established(
            Capability::FullControl,
            Permissions::all(),
            Capability::FullControl,
            Permissions::all(),
        );
        let msg = host
            .send_clipboard(ClipboardFormat::Text, b"from-host".to_vec(), 2_000)
            .unwrap();
        let out = deliver_ctrl(&mut ctrl, &host_fp(), &[msg], 2_100);
        assert!(matches!(
            &out.events[0],
            ControllerEvent::ClipboardReceived { data, .. } if data == b"from-host"
        ));
        let session_id = host.session_info().unwrap().session_id;
        let evil = RemoteMessage::Input(InputEventMsg {
            session_id,
            seq: 99,
            event: InputEvent::Key {
                code: (0x07 << 16) | 0x04,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        });
        let out = deliver_ctrl(&mut ctrl, &host_fp(), &[evil], 2_200);
        assert!(matches!(
            out.events[0],
            ControllerEvent::MessageDropped { .. }
        ));
    }

    #[test]
    fn unpair_and_wrong_peer_end() {
        let (mut host, _ctrl) = established(
            Capability::FullControl,
            Permissions::all(),
            Capability::FullControl,
            Permissions::all(),
        );
        let session_id = host.session_info().unwrap().session_id;
        // 第三方冒充结束会话:丢弃,会话仍在
        let evil_end = RemoteMessage::End(RemoteEnd {
            session_id,
            request_id: 0,
            reason: EndReason::UserEnded,
            message: String::new(),
        });
        let out = deliver_host(&mut host, &fp('c'), &[evil_end], 2_000);
        assert!(matches!(out.events[0], HostEvent::MessageDropped { .. }));
        assert!(host.indicator().is_some());
        // 取消配对立即撤销会话
        let out = host.on_peer_unpaired(&ctrl_fp(), 2_100);
        assert!(matches!(
            out.events[0],
            HostEvent::SessionEnded {
                reason: EndReason::Revoked,
                ..
            }
        ));
        assert!(matches!(out.send[0], RemoteMessage::End(_)));
        assert!(host.indicator().is_none());
    }

    #[test]
    fn stale_and_replayed_seq_dropped() {
        let (mut host, mut ctrl) = established(
            Capability::FullControl,
            Permissions::all(),
            Capability::FullControl,
            Permissions::all(),
        );
        let out = ctrl
            .send_input(
                InputEvent::MouseButton {
                    display_id: 0,
                    x: 1,
                    y: 1,
                    button: MouseButton::Left,
                    pressed: true,
                    click_count: 1,
                },
                2_000,
            )
            .unwrap();
        let msg = out.send[0].clone();
        let out = deliver_host(&mut host, &ctrl_fp(), &[msg.clone()], 2_010);
        assert!(matches!(out.events[0], HostEvent::Input(_)));
        // 重放同一条:丢弃
        let out = deliver_host(&mut host, &ctrl_fp(), &[msg], 2_020);
        assert!(matches!(
            out.events[0],
            HostEvent::InputDropped {
                reason: "stale seq",
                ..
            }
        ));
    }

    #[test]
    fn safety_code_and_password_primitives() {
        assert_eq!(safety_code(&host_fp(), &ctrl_fp()), safety_code(&ctrl_fp(), &host_fp()));
        assert_eq!(safety_code(&host_fp(), &ctrl_fp()).len(), 6);
        assert_eq!(short_fingerprint(&host_fp()), "aaaa aaaa aaaa aaaa");
        assert!(is_valid_fingerprint(&host_fp()));
        assert!(!is_valid_fingerprint("xyz"));
        assert_eq!(norm_to_micro(0.5).unwrap(), 500_000);
        assert!(norm_to_micro(1.5).is_err());
        assert!(norm_to_micro(f32::NAN).is_err());
        assert!((micro_to_norm(500_000) - 0.5).abs() < 1e-6);

        let v = unattended_verifier(&host_fp(), "correct-horse");
        let p1 = password_proof(&v, 1, &ctrl_fp(), &host_fp(), 100);
        let p2 = password_proof(&v, 2, &ctrl_fp(), &host_fp(), 100);
        assert_ne!(p1, p2);
        assert!(constant_time_eq(&p1, &p1));
        assert!(!constant_time_eq(&p1, &p2));
        assert!(!constant_time_eq(&p1, &p1[..16]));
        // 不同被控机同密码校验值不同(指纹作盐)
        assert_ne!(v, unattended_verifier(&fp('c'), "correct-horse"));
    }

    #[test]
    fn log_cap_and_export() {
        let mut log = MemoryLog::with_cap(2);
        for i in 0..3 {
            log.append(&LogEntry {
                ts_ms: i,
                session_id: 1,
                peer_fingerprint: ctrl_fp(),
                kind: LogKind::InputInjected,
                detail: format!("e{i} \"quoted\""),
            });
        }
        assert_eq!(log.len(), 2);
        assert_eq!(log.dropped_count(), 1);
        let json = log.export_json_lines();
        assert!(json.starts_with("{\"dropped\":1}"));
        assert!(json.contains("\\\"quoted\\\""));
        assert!(log.export_text_lines().contains("# dropped 1"));
    }
}
