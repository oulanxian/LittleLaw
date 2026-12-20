//! 真实软编/软解:libvpx VP8/VP9(运行时 dlopen,零链接期依赖)。
//!
//! # 选型结论(2026-12-20 核查 crates.io + 本机实测)
//!
//! - 纯 Rust 无成熟 VP8/VP9 编码器(见 llcore remote_media
//!   回退节)。`rav1e` 是纯 Rust AV1 编码器,但无配套纯 Rust
//!   AV1 解码器(dav1d 是 C 库),且实时屏幕软编代价最高,
//!   不作第一条真媒体链。
//! - `vpx-encode`(0.6.2)/`env-libvpx-sys`(5.1.3)/
//!   `vpx`(0.3.1)/`vpx-sys`(0.1.1) 都是 libvpx 的 FFI
//!   封装,构建期需要 libvpx-dev(pkg-config + 头文件 +
//!   `libvpx.so` 链接名)。把它们做成 llwebrtc 的硬依赖,
//!   会让所有 Linux 构建机/CI 都必须装 -dev 包,缺包则整
//!   crate 编不过——而软编在产品里本来就是**可选回退档**
//!   (硬编优先,见 encoder_chain),不该有这种耦合。
//! - `openh264`(0.9.10)默认 `source` feature 把 Cisco
//!   OpenH264 C++ 源码编进产物,自带编解码、无系统依赖,
//!   是 H264 软档的好候选;但它只有 H264,且引入 C++ 编译
//!   与专利池授权标注问题。VP8/VP9 是 WebRTC 必备集
//!   (浏览器对端必支持),优先打通 VPx;H264 软档后续可
//!   再评估 openh264 接入同一 trait。
//! - 本机现状:Linux 有运行时 `libvpx.so.9`(1.14.0,
//!   VP8+VP9 编解码齐全),无 -dev 包时无头文件、无
//!   `libvpx.so` 链接名。`apt install libvpx-dev` 可得
//!   头文件(已装并核对 ABI 偏移,见下),但运行时并不需要。
//!
//! 因此本模块走**运行时 dlopen + 手写最小 FFI**:
//! - 链接期零依赖:cargo test 在无 libvpx 的机器上照样编
//!   过,运行时 [`probe`] 返回 None,回退链跳过软 VPx 档,
//!   与"软编未打包"的既有语义一致,不假装可用。
//! - 打包分发时把 libvpx 动态库随壳一起发,用环境变量
//!   `LL_VPX_LIBRARY` 指路径;或用系统库
//!   (Linux 发行版普遍自带 libvpx.so.9/8/7)。
//! - FFI 只用 libvpx 稳定 C ABI 的一小部分。结构体不按
//!   Rust repr 猜:分配超尺寸零初始化缓冲,只读写经
//!   libvpx 1.14 头文件实测偏移的早期字段
//!   (enc_cfg 的 g_w/g_h/g_timebase/rc_target_bitrate 等,
//!   这些字段自 libvpx 1.3 起未移动),其余由
//!   `vpx_codec_enc_config_default` 填充;init 时传 ABI
//!   版本号,版本不符 libvpx 返回 ABI_MISMATCH 而不是
//!   默默写坏内存——此时逐个试已知 ABI 版本,全失败则
//!   报错走回退,不硬撑。
//!
//! # 接入回退链
//!
//! [`VpxEncoder`] 实现 llcore `VideoEncoder`(codec=VP8/VP9,
//! is_hardware=false),[`build_fallback_encoder`] 把链上
//! 软 VP9/软 VP8 档实例化注入 `FallbackEncoder`;硬档仍由
//! 平台层注入(本模块不冒充硬编)。能力声明经
//! [`capabilities`] 给出 encode_sw/decode_sw=true,但
//! `sw_encode_perf_ok` 保持 false——必须经
//! [`measure_sw_perf`] 真编码实测过性能门才置位,与
//! llcore 的"未测不启用"约定一致。
//!
//! # 诚实边界
//!
//! - 只在 Linux 本机实测(libvpx 1.14.0)。macOS/Windows
//!   的 dlopen 路径写了候选库名但未验证;移动端不用本
//!   模块(Android 系统 c2.android.vp8/vp9、iOS 无 VPx)。
//! - 色彩:BGRA/RGBA→I420 用 BT.601 limited range
//!   (WebRTC VP8/VP9 惯例),NV12 假设同 range 直转。
//!   HDR/广色域桌面未处理,截屏源若给 BT.709 需平台层
//!   先转换或将来加 colorspace 协商。
//! - 奇数宽高:编码尺寸向上取偶(边缘复制填充),
//!   EncodedFrame 的 width/height 为编码尺寸,解码端
//!   渲染时按信封尺寸裁剪/缩放。
//! - 未做:VP9 SVC/空间层、simulcast 多路编码、
//!   屏幕内容专用调优(VP9E_SET_TUNE_CONTENT)、
//!   RTCP PLI 自动联动(force_keyframe 入口已备)。

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
use std::sync::Arc;
use std::time::Instant;

use llcore::error::{Error, Result};
use llcore::remote_media::{CodecSupport, NegotiatedCodec, QosPolicy, SwPerfProbe, VideoCodec};
use llcore::remote_pipeline::{
    CapturedFrame, EncodedFrame, FallbackEncoder, PayloadKind, PixelFormat, VideoEncoder,
};

// ---------------------------------------------------------------------
// libvpx C ABI 常量(经 1.14.0 头文件核对;偏移见模块头说明)
// ---------------------------------------------------------------------

const VPX_CODEC_OK: c_int = 0;
const VPX_CODEC_ABI_MISMATCH: c_int = 3;
const VPX_IMG_FMT_I420: c_int = 258; // (2<<8)|2
const VPX_CS_BT_601: c_int = 1;
const VPX_CR_STUDIO_RANGE: c_int = 0;
const VPX_DL_REALTIME: c_ulong = 1;
const VPX_EFLAG_FORCE_KF: u32 = 1 << 0;
const VPX_FRAME_IS_KEY: u32 = 0x1;
const VPX_CODEC_CX_FRAME_PKT: c_int = 0;
const VPX_CBR: u32 = 1;
const VPX_KF_AUTO: u32 = 1;
const VPX_ERROR_RESILIENT_DEFAULT: u32 = 1;
/// VP8/VP9 共用此 control id 设 cpuused(VP9 无独立符号)。
const VP8E_SET_CPUUSED: c_int = 13;
const VP8E_SET_TOKEN_PARTITIONS: c_int = 18;
const VP9E_SET_TILE_COLUMNS: c_int = 33;
const VP9E_SET_ROW_MT: c_int = 55;

// vpx_codec_enc_cfg_t 字段偏移(字节,libvpx 1.14 头文件实测)。
mod enc_cfg_off {
    pub const G_THREADS: usize = 4;
    pub const G_W: usize = 12;
    pub const G_H: usize = 16;
    pub const G_TIMEBASE_NUM: usize = 28;
    pub const G_TIMEBASE_DEN: usize = 32;
    pub const G_ERROR_RESILIENT: usize = 36;
    pub const G_LAG_IN_FRAMES: usize = 44;
    pub const RC_END_USAGE: usize = 72;
    pub const RC_TARGET_BITRATE: usize = 112; // kbit/s
    pub const KF_MODE: usize = 160;
    pub const KF_MIN_DIST: usize = 164;
    pub const KF_MAX_DIST: usize = 168;
}
// vpx_image_t 字段偏移(字节,同上)。
mod img_off {
    pub const FMT: usize = 0;
    pub const CS: usize = 4;
    pub const RANGE: usize = 8;
    pub const D_W: usize = 24;
    pub const D_H: usize = 28;
    pub const PLANES: usize = 48; // unsigned char *planes[4]
    pub const STRIDE: usize = 80; // int stride[4]
}
// vpx_codec_cx_pkt_t 字段偏移(字节,同上)。
mod pkt_off {
    pub const KIND: usize = 0;
    pub const FRAME_BUF: usize = 8;
    pub const FRAME_SZ: usize = 16;
    pub const FRAME_FLAGS: usize = 40;
}

/// 已知 encoder ABI 版本(新→旧)。1.14=34;更早版本随
/// ext-ratectrl/tpl 子版本递减。逐个试,ABI_MISMATCH 才
/// 换下一个,其它错误直接上抛。
const ENC_ABI_CANDIDATES: &[c_int] = &[34, 33, 32, 31, 30, 29, 28, 27, 26, 25, 24, 23, 22, 21, 20];
/// decoder ABI:1.14=12,历史版本 11/10/9。
const DEC_ABI_CANDIDATES: &[c_int] = &[12, 11, 10, 9];

type CodecIface = c_void;
type CodecCtx = c_void;
type CodecCfg = c_void;
type Image = c_void;

type FnVersionStr = unsafe extern "C" fn() -> *const c_char;
type FnVersion = unsafe extern "C" fn() -> c_int;
type FnErrToString = unsafe extern "C" fn(c_int) -> *const c_char;
type FnIface = unsafe extern "C" fn() -> *mut CodecIface;
type FnEncConfigDefault = unsafe extern "C" fn(*mut CodecIface, *mut CodecCfg, c_uint) -> c_int;
type FnEncInitVer =
    unsafe extern "C" fn(*mut CodecCtx, *mut CodecIface, *const CodecCfg, i64, c_int) -> c_int;
type FnEncConfigSet = unsafe extern "C" fn(*mut CodecCtx, *const CodecCfg) -> c_int;
type FnEncode =
    unsafe extern "C" fn(*mut CodecCtx, *const Image, i64, c_ulong, u32, c_ulong) -> c_int;
type FnGetCxData = unsafe extern "C" fn(*mut CodecCtx, *mut *const c_void) -> *const c_void;
type FnDecInitVer =
    unsafe extern "C" fn(*mut CodecCtx, *mut CodecIface, *const CodecCfg, i64, c_int) -> c_int;
type FnDecode =
    unsafe extern "C" fn(*mut CodecCtx, *const u8, c_uint, *mut c_void, c_ulong) -> c_int;
type FnGetFrame = unsafe extern "C" fn(*mut CodecCtx, *mut *const c_void) -> *mut Image;
type FnDestroy = unsafe extern "C" fn(*mut CodecCtx) -> c_int;
type FnControl = unsafe extern "C" fn(*mut CodecCtx, c_int, ...) -> c_int;
type FnImgAlloc = unsafe extern "C" fn(*mut Image, c_int, c_uint, c_uint, c_uint) -> *mut Image;
type FnImgFree = unsafe extern "C" fn(*mut Image);

struct Lib {
    _handle: *mut c_void,
    version_str: FnVersionStr,
    version: FnVersion,
    err_to_string: FnErrToString,
    vp8_cx: FnIface,
    vp9_cx: FnIface,
    vp8_dx: FnIface,
    vp9_dx: FnIface,
    enc_config_default: FnEncConfigDefault,
    enc_init_ver: FnEncInitVer,
    enc_config_set: FnEncConfigSet,
    encode: FnEncode,
    get_cx_data: FnGetCxData,
    dec_init_ver: FnDecInitVer,
    decode: FnDecode,
    get_frame: FnGetFrame,
    destroy: FnDestroy,
    control: FnControl,
    img_alloc: FnImgAlloc,
    img_free: FnImgFree,
}

// dlopen 句柄与函数指针在进程生命周期内只读,可跨线程共享;
// 每个编解码器实例独占自己的 ctx,不共享可变状态。
unsafe impl Send for Lib {}
unsafe impl Sync for Lib {}

#[cfg(unix)]
mod dl {
    use std::ffi::{c_char, c_int, c_void};
    extern "C" {
        pub fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    pub const RTLD_NOW: c_int = 2;
    pub const RTLD_LOCAL: c_int = 0;
}

fn candidate_library_names() -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(p) = std::env::var("LL_VPX_LIBRARY") {
        if !p.is_empty() {
            names.push(p);
        }
    }
    // 系统库候选:Linux soname 版本 9(1.14)→6(1.8)逐级试;
    // macOS Homebrew/打包名;Windows 打包名(未实测,见边界)。
    for n in [
        "libvpx.so.9",
        "libvpx.so.8",
        "libvpx.so.7",
        "libvpx.so.6",
        "libvpx.so",
        "libvpx.dylib",
        "libvpx.9.dylib",
        "vpx.dll",
        "libvpx.dll",
    ] {
        names.push(n.to_string());
    }
    names
}

#[cfg(unix)]
fn load_lib() -> Option<Arc<Lib>> {
    use std::ffi::CString;
    for name in candidate_library_names() {
        let cname = CString::new(name).ok()?;
        let handle = unsafe { dl::dlopen(cname.as_ptr(), dl::RTLD_NOW | dl::RTLD_LOCAL) };
        if handle.is_null() {
            continue;
        }
        macro_rules! sym {
            ($s:literal, $t:ty) => {{
                let cs = CString::new($s).unwrap();
                let p = unsafe { dl::dlsym(handle, cs.as_ptr()) };
                if p.is_null() {
                    // 缺任一必需符号即视为不可用,换下一个候选。
                    continue;
                }
                unsafe { std::mem::transmute::<*mut std::ffi::c_void, $t>(p) }
            }};
        }
        let lib = Lib {
            _handle: handle,
            version_str: sym!("vpx_codec_version_str", FnVersionStr),
            version: sym!("vpx_codec_version", FnVersion),
            err_to_string: sym!("vpx_codec_err_to_string", FnErrToString),
            vp8_cx: sym!("vpx_codec_vp8_cx", FnIface),
            vp9_cx: sym!("vpx_codec_vp9_cx", FnIface),
            vp8_dx: sym!("vpx_codec_vp8_dx", FnIface),
            vp9_dx: sym!("vpx_codec_vp9_dx", FnIface),
            enc_config_default: sym!("vpx_codec_enc_config_default", FnEncConfigDefault),
            enc_init_ver: sym!("vpx_codec_enc_init_ver", FnEncInitVer),
            enc_config_set: sym!("vpx_codec_enc_config_set", FnEncConfigSet),
            encode: sym!("vpx_codec_encode", FnEncode),
            get_cx_data: sym!("vpx_codec_get_cx_data", FnGetCxData),
            dec_init_ver: sym!("vpx_codec_dec_init_ver", FnDecInitVer),
            decode: sym!("vpx_codec_decode", FnDecode),
            get_frame: sym!("vpx_codec_get_frame", FnGetFrame),
            destroy: sym!("vpx_codec_destroy", FnDestroy),
            control: sym!("vpx_codec_control_", FnControl),
            img_alloc: sym!("vpx_img_alloc", FnImgAlloc),
            img_free: sym!("vpx_img_free", FnImgFree),
        };
        return Some(Arc::new(lib));
    }
    None
}

#[cfg(not(unix))]
fn load_lib() -> Option<Arc<Lib>> {
    // Windows LoadLibrary 路径未实测,不假装支持:返回 None,
    // 回退链跳过软 VPx(平台硬编/MediaFoundation 仍可用)。
    None
}

fn lib() -> Option<Arc<Lib>> {
    static LIB: std::sync::OnceLock<Option<Arc<Lib>>> = std::sync::OnceLock::new();
    LIB.get_or_init(load_lib).clone()
}

impl Lib {
    fn err_string(&self, err: c_int) -> String {
        unsafe {
            let p = (self.err_to_string)(err);
            if p.is_null() {
                format!("vpx error {err}")
            } else {
                std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    }
    fn check(&self, what: &str, err: c_int) -> Result<()> {
        if err == VPX_CODEC_OK {
            Ok(())
        } else {
            Err(Error::Io(format!(
                "libvpx {what}: {} ({err})",
                self.err_string(err)
            )))
        }
    }
    fn cx_iface(&self, codec: VideoCodec) -> Result<*mut CodecIface> {
        Ok(match codec {
            VideoCodec::Vp8 => unsafe { (self.vp8_cx)() },
            VideoCodec::Vp9 => unsafe { (self.vp9_cx)() },
            _ => return Err(Error::Arg("libvpx only supports vp8/vp9")),
        })
    }
    fn dx_iface(&self, codec: VideoCodec) -> Result<*mut CodecIface> {
        Ok(match codec {
            VideoCodec::Vp8 => unsafe { (self.vp8_dx)() },
            VideoCodec::Vp9 => unsafe { (self.vp9_dx)() },
            _ => return Err(Error::Arg("libvpx only supports vp8/vp9")),
        })
    }
}

/// libvpx 可用性探针结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpxInfo {
    /// 如 "v1.14.0"。
    pub version_str: String,
    /// (major<<16)|(minor<<8)|patch。
    pub version: u32,
}

/// 探测运行时 libvpx。None = 未打包/系统无此库,软 VPx
/// 档不可用(回退链应跳过,而不是报错黑屏)。
pub fn probe() -> Option<VpxInfo> {
    let lib = lib()?;
    let version_str = unsafe {
        let p = (lib.version_str)();
        if p.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
    };
    let version = unsafe { (lib.version)() } as u32;
    Some(VpxInfo {
        version_str,
        version,
    })
}

/// 软 VPx 能力声明(供 capability 交集/协商):库在则
/// VP8/VP9 软编软解为 true;`sw_encode_perf_ok` 恒 false,
/// 须 [`measure_sw_perf`] 实测后由调用方置位。
pub fn capabilities() -> Vec<(VideoCodec, CodecSupport)> {
    if probe().is_none() {
        return Vec::new();
    }
    let support = CodecSupport {
        encode_hw: false,
        encode_sw: true,
        decode_hw: false,
        decode_sw: true,
        sw_encode_perf_ok: false,
    };
    vec![(VideoCodec::Vp9, support), (VideoCodec::Vp8, support)]
}

// 超尺寸零初始化缓冲:ctx 实测 56B、enc_cfg 504B(1.14),
// 分配 128B/1024B 留足未来字段增长余量;libvpx 只写自己
// ABI 版本的结构体大小,ABI 版本协商保证不越界写。
type CtxBuf = Box<[u64; 16]>;
type CfgBuf = Box<[u64; 128]>;

fn write_u32(buf: &mut [u64], off: usize, v: u32) {
    let p = buf.as_mut_ptr() as *mut u8;
    unsafe { std::ptr::write_unaligned(p.add(off) as *mut u32, v) }
}
fn write_i32(buf: &mut [u64], off: usize, v: i32) {
    write_u32(buf, off, v as u32)
}
unsafe fn read_u32(ptr: *const c_void, off: usize) -> u32 {
    std::ptr::read_unaligned((ptr as *const u8).add(off) as *const u32)
}
unsafe fn read_i32(ptr: *const c_void, off: usize) -> i32 {
    read_u32(ptr, off) as i32
}
unsafe fn read_ptr(ptr: *const c_void, off: usize) -> *mut u8 {
    std::ptr::read_unaligned((ptr as *const u8).add(off) as *const *mut u8)
}
unsafe fn read_usize(ptr: *const c_void, off: usize) -> usize {
    std::ptr::read_unaligned((ptr as *const u8).add(off) as *const usize)
}

// ---------------------------------------------------------------------
// 编码器
// ---------------------------------------------------------------------

/// libvpx VP8/VP9 软编码器(实时模式:CBR、lag=0、
/// error-resilient、realtime deadline)。
pub struct VpxEncoder {
    lib: Arc<Lib>,
    codec: VideoCodec,
    ctx: Option<CtxBuf>,
    cfg: CfgBuf,
    img: *mut Image,
    coded_w: u32,
    coded_h: u32,
    bitrate_bps: u32,
    fps: u32,
    pts: i64,
    force_keyframe_next: bool,
    frames_encoded: u64,
    last_encode_ms: u32,
}

// ctx/img 为本实例独占的堆对象,移动到其它线程使用安全
// (libvpx 单实例非线程安全,但 &mut self 保证串行)。
unsafe impl Send for VpxEncoder {}

impl VpxEncoder {
    /// 创建编码器。codec 须 VP8/VP9;libvpx 缺失返回 Err
    /// (回退链据此跳过本档)。初始码率/帧率在首帧 encode
    /// 时按 QoS policy 校准,这里给桌面常用起点。
    pub fn new(codec: VideoCodec) -> Result<Self> {
        let lib = lib().ok_or_else(|| {
            Error::Io("libvpx not available (not bundled and no system libvpx)".into())
        })?;
        // 校验 codec 合法性(非 VPx 直接拒)。
        lib.cx_iface(codec)?;
        Ok(VpxEncoder {
            lib,
            codec,
            ctx: None,
            cfg: Box::new([0u64; 128]),
            img: std::ptr::null_mut(),
            coded_w: 0,
            coded_h: 0,
            bitrate_bps: 2_000_000,
            fps: 30,
            pts: 0,
            force_keyframe_next: true,
            frames_encoded: 0,
            last_encode_ms: 0,
        })
    }

    pub fn frames_encoded(&self) -> u64 {
        self.frames_encoded
    }
    /// 最近一帧编码耗时 ms(喂 SwPerfProbe/QoS)。
    pub fn last_encode_ms(&self) -> u32 {
        self.last_encode_ms
    }

    fn fill_cfg(&mut self, coded_w: u32, coded_h: u32) -> Result<()> {
        let iface = self.lib.cx_iface(self.codec)?;
        let cfg_ptr = self.cfg.as_mut_ptr() as *mut CodecCfg;
        let err = unsafe { (self.lib.enc_config_default)(iface, cfg_ptr, 0) };
        self.lib.check("enc_config_default", err)?;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4) as u32;
        let cfg = &mut self.cfg[..];
        write_u32(cfg, enc_cfg_off::G_THREADS, threads);
        write_u32(cfg, enc_cfg_off::G_W, coded_w);
        write_u32(cfg, enc_cfg_off::G_H, coded_h);
        write_i32(cfg, enc_cfg_off::G_TIMEBASE_NUM, 1);
        write_i32(cfg, enc_cfg_off::G_TIMEBASE_DEN, self.fps.max(1) as i32);
        // 丢包后参考帧损坏可恢复(WebRTC 弱网必需)。
        write_u32(
            cfg,
            enc_cfg_off::G_ERROR_RESILIENT,
            VPX_ERROR_RESILIENT_DEFAULT,
        );
        write_u32(cfg, enc_cfg_off::G_LAG_IN_FRAMES, 0);
        write_u32(cfg, enc_cfg_off::RC_END_USAGE, VPX_CBR);
        write_u32(
            cfg,
            enc_cfg_off::RC_TARGET_BITRATE,
            (self.bitrate_bps / 1000).max(50),
        );
        write_u32(cfg, enc_cfg_off::KF_MODE, VPX_KF_AUTO);
        write_u32(cfg, enc_cfg_off::KF_MIN_DIST, 0);
        // 约 4 秒一关键帧兜底;PLI/切换时强制关键帧另行触发。
        write_u32(cfg, enc_cfg_off::KF_MAX_DIST, (self.fps.max(1) * 4).max(30));
        Ok(())
    }

    fn init_ctx(&mut self, coded_w: u32, coded_h: u32) -> Result<()> {
        self.destroy_ctx();
        self.fill_cfg(coded_w, coded_h)?;
        let iface = self.lib.cx_iface(self.codec)?;
        let mut last_err = VPX_CODEC_ABI_MISMATCH;
        for &abi in ENC_ABI_CANDIDATES {
            let mut ctx: CtxBuf = Box::new([0u64; 16]);
            let err = unsafe {
                (self.lib.enc_init_ver)(
                    ctx.as_mut_ptr() as *mut CodecCtx,
                    iface,
                    self.cfg.as_ptr() as *const CodecCfg,
                    0,
                    abi,
                )
            };
            if err == VPX_CODEC_OK {
                self.ctx = Some(ctx);
                self.coded_w = coded_w;
                self.coded_h = coded_h;
                self.pts = 0;
                self.force_keyframe_next = true;
                self.apply_controls()?;
                self.alloc_image(coded_w, coded_h)?;
                return Ok(());
            }
            last_err = err;
            if err != VPX_CODEC_ABI_MISMATCH {
                break;
            }
        }
        Err(Error::Io(format!(
            "libvpx enc_init {}: {} ({last_err})",
            self.codec.as_str(),
            self.lib.err_string(last_err)
        )))
    }

    fn apply_controls(&mut self) -> Result<()> {
        let ctx = self
            .ctx
            .as_mut()
            .ok_or(Error::Arg("encoder not initialized"))?
            .as_mut_ptr() as *mut CodecCtx;
        // cpuused:VP8 正值越快(实时桌面取 6,质量/速度折中);
        // VP9 实时档 0..9 取 5。均配合 VPX_DL_REALTIME。
        let cpuused: c_int = match self.codec {
            VideoCodec::Vp8 => 6,
            _ => 5,
        };
        let err = unsafe { (self.lib.control)(ctx, VP8E_SET_CPUUSED, cpuused) };
        self.lib.check("set cpuused", err)?;
        match self.codec {
            VideoCodec::Vp8 => {
                // 4 个 token 分区配合多线程编码。
                let err = unsafe { (self.lib.control)(ctx, VP8E_SET_TOKEN_PARTITIONS, 2 as c_int) };
                self.lib.check("set token partitions", err)?;
            }
            VideoCodec::Vp9 => {
                let tile_cols: c_int = if self.coded_w >= 1280 {
                    2
                } else if self.coded_w >= 640 {
                    1
                } else {
                    0
                };
                let err = unsafe { (self.lib.control)(ctx, VP9E_SET_TILE_COLUMNS, tile_cols) };
                self.lib.check("set tile columns", err)?;
                let err = unsafe { (self.lib.control)(ctx, VP9E_SET_ROW_MT, 1 as c_uint) };
                self.lib.check("set row mt", err)?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn alloc_image(&mut self, w: u32, h: u32) -> Result<()> {
        if !self.img.is_null() {
            unsafe { (self.lib.img_free)(self.img) };
            self.img = std::ptr::null_mut();
        }
        let img = unsafe { (self.lib.img_alloc)(std::ptr::null_mut(), VPX_IMG_FMT_I420, w, h, 1) };
        if img.is_null() {
            return Err(Error::Io("libvpx img_alloc failed".into()));
        }
        // 标注色彩空间与 range,与转换口径一致(BT.601 limited)。
        unsafe {
            std::ptr::write_unaligned((img as *mut u8).add(img_off::CS) as *mut i32, VPX_CS_BT_601);
            std::ptr::write_unaligned(
                (img as *mut u8).add(img_off::RANGE) as *mut i32,
                VPX_CR_STUDIO_RANGE,
            );
        }
        self.img = img;
        Ok(())
    }

    fn destroy_ctx(&mut self) {
        if let Some(mut ctx) = self.ctx.take() {
            unsafe { (self.lib.destroy)(ctx.as_mut_ptr() as *mut CodecCtx) };
        }
        if !self.img.is_null() {
            unsafe { (self.lib.img_free)(self.img) };
            self.img = std::ptr::null_mut();
        }
        self.coded_w = 0;
        self.coded_h = 0;
    }

    /// 码率/帧率在线调整:改 cfg 后 enc_config_set;
    /// 失败则标记重建(下一帧 reinit + 强制关键帧)。
    fn apply_rate(&mut self) {
        if self.ctx.is_none() {
            return;
        }
        let cfg = &mut self.cfg[..];
        write_i32(cfg, enc_cfg_off::G_TIMEBASE_DEN, self.fps.max(1) as i32);
        write_u32(
            cfg,
            enc_cfg_off::RC_TARGET_BITRATE,
            (self.bitrate_bps / 1000).max(50),
        );
        write_u32(cfg, enc_cfg_off::KF_MAX_DIST, (self.fps.max(1) * 4).max(30));
        let ctx = self.ctx.as_mut().unwrap().as_mut_ptr() as *mut CodecCtx;
        let err = unsafe { (self.lib.enc_config_set)(ctx, self.cfg.as_ptr() as *const CodecCfg) };
        if err != VPX_CODEC_OK {
            // 配置不被接受(如帧率跳变):销毁,下一帧按新参数重建。
            self.destroy_ctx();
        }
    }
}

impl Drop for VpxEncoder {
    fn drop(&mut self) {
        self.destroy_ctx();
    }
}

impl VideoEncoder for VpxEncoder {
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        policy: &QosPolicy,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        frame.validate()?;
        // QoS policy 为权威码率/帧率来源(set_* 为预置)。
        let want_bitrate = policy.bitrate_bps.max(50_000);
        let want_fps = policy.fps.clamp(1, 120);
        if want_bitrate != self.bitrate_bps || want_fps != self.fps {
            self.bitrate_bps = want_bitrate;
            self.fps = want_fps;
            self.apply_rate();
        }
        let coded_w = frame.width + (frame.width & 1);
        let coded_h = frame.height + (frame.height & 1);
        if self.ctx.is_none() || coded_w != self.coded_w || coded_h != self.coded_h {
            self.init_ctx(coded_w, coded_h)?;
        }
        convert_to_i420(frame, self.img)?;
        let force = force_keyframe || policy.force_keyframe || self.force_keyframe_next;
        let flags = if force { VPX_EFLAG_FORCE_KF } else { 0 };
        let ctx = self.ctx.as_mut().unwrap().as_mut_ptr() as *mut CodecCtx;
        let started = Instant::now();
        let err = unsafe { (self.lib.encode)(ctx, self.img, self.pts, 1, flags, VPX_DL_REALTIME) };
        self.lib.check("encode", err)?;
        self.pts += 1;
        // 取出全部输出包(lag=0 时通常一帧一包;VP9 超帧/
        // 分区时多包拼成一帧载荷,与 RTP 打包口径一致)。
        let mut payload = Vec::new();
        let mut keyframe = false;
        let mut iter: *const c_void = std::ptr::null();
        loop {
            let pkt = unsafe { (self.lib.get_cx_data)(ctx, &mut iter) };
            if pkt.is_null() {
                break;
            }
            unsafe {
                if read_i32(pkt, pkt_off::KIND) != VPX_CODEC_CX_FRAME_PKT {
                    continue;
                }
                let buf = read_ptr(pkt, pkt_off::FRAME_BUF);
                let sz = read_usize(pkt, pkt_off::FRAME_SZ);
                let pflags = read_u32(pkt, pkt_off::FRAME_FLAGS);
                if pflags & VPX_FRAME_IS_KEY != 0 {
                    keyframe = true;
                }
                if !buf.is_null() && sz > 0 {
                    payload.extend_from_slice(std::slice::from_raw_parts(buf, sz));
                }
            }
        }
        self.last_encode_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        if payload.is_empty() {
            // 编码器缓冲/丢帧(rc drop):非失败,下一帧继续;
            // 若本帧要求关键帧则保持强制标记。
            self.force_keyframe_next = force;
            return Ok(None);
        }
        self.force_keyframe_next = false;
        self.frames_encoded += 1;
        Ok(Some(EncodedFrame {
            payload_kind: PayloadKind::Bitstream(self.codec),
            keyframe,
            display_id: frame.display_id,
            width: coded_w,
            height: coded_h,
            timestamp_ms: frame.timestamp_ms,
            sequence: frame.sequence,
            payload,
        }))
    }

    fn set_bitrate_bps(&mut self, bps: u32) -> bool {
        if bps == 0 {
            return false;
        }
        self.bitrate_bps = bps.max(50_000);
        self.apply_rate();
        true
    }
    fn set_fps(&mut self, fps: u32) -> bool {
        if fps == 0 || fps > 120 {
            return false;
        }
        self.fps = fps;
        self.apply_rate();
        true
    }
    fn name(&self) -> &'static str {
        match self.codec {
            VideoCodec::Vp8 => "libvpx-vp8-sw",
            _ => "libvpx-vp9-sw",
        }
    }
    fn codec(&self) -> Option<VideoCodec> {
        Some(self.codec)
    }
    fn is_hardware(&self) -> bool {
        false
    }
}

/// 把回退链上的软 VP9/软 VP8 档实例化为真 libvpx 编码器,
/// 注入 `FallbackEncoder`。硬档实例由平台层另行注入时
/// 用 [`build_fallback_encoder_with`]。链上无软 VPx 档、
/// 或 libvpx 缺失且无其它实例时返回 Err(调用方降级
/// 截图模式并明示)。
pub fn build_fallback_encoder(chain: Vec<NegotiatedCodec>) -> Result<FallbackEncoder> {
    build_fallback_encoder_with(chain, Vec::new())
}

/// 同上,允许调用方先注入硬编等其它档位实例;软 VPx 档
/// 自动补齐(调用方已注入同档时不覆盖)。
pub fn build_fallback_encoder_with(
    chain: Vec<NegotiatedCodec>,
    mut encoders: Vec<(NegotiatedCodec, Box<dyn VideoEncoder>)>,
) -> Result<FallbackEncoder> {
    for tier in &chain {
        if tier.encode_hw || !matches!(tier.codec, VideoCodec::Vp8 | VideoCodec::Vp9) {
            continue;
        }
        if encoders
            .iter()
            .any(|(n, _)| n.codec == tier.codec && n.encode_hw == tier.encode_hw)
        {
            continue;
        }
        // libvpx 缺失时跳过本档(FallbackEncoder 会继续降级;
        // 全无实例时构造报错,不假装可用)。
        if let Ok(enc) = VpxEncoder::new(tier.codec) {
            encoders.push((*tier, Box::new(enc) as Box<dyn VideoEncoder>));
        }
    }
    FallbackEncoder::new(chain, encoders)
}

/// 软编性能门实测:用桌面类合成帧(渐变 + 移动窗口块 +
/// 文字状条纹)真编码 `frames` 帧,耗时喂 SwPerfProbe。
/// 调用方把 verdict 填回 CodecSupport.sw_encode_perf_ok
/// 后再协商;未测/不达标软档不入链。
pub fn measure_sw_perf(
    codec: VideoCodec,
    width: u32,
    height: u32,
    fps: u32,
    frames: u32,
) -> Result<SwPerfProbe> {
    let mut enc = VpxEncoder::new(codec)?;
    let policy = QosPolicy {
        bitrate_bps: llcore::remote_media::VideoQos::ceiling_bps(codec, width, height, fps) / 2,
        fps,
        scale_divisor: 1,
        force_keyframe: false,
    };
    let mut probe = SwPerfProbe::new(fps);
    for seq in 1..=frames.max(1) as u64 {
        let frame = synthetic_desktop_frame(width, height, seq);
        let started = Instant::now();
        let _ = enc.encode(&frame, &policy, seq == 1)?;
        // 首帧含编码器初始化,不计入样本。
        if seq > 1 {
            probe.record(started.elapsed().as_millis().min(u32::MAX as u128) as u32);
        }
    }
    Ok(probe)
}

/// 桌面类合成帧(BGRA):静态渐变背景 + 移动窗口 + 高频
/// 条纹区,近似真实桌面编码难度(比纯噪声易、比纯色难)。
/// loopback/性能实测共用,像素校验可复现。
pub fn synthetic_desktop_frame(width: u32, height: u32, seq: u64) -> CapturedFrame {
    let stride = width * 4;
    let mut data = vec![0u8; (stride * height) as usize];
    let box_w = (width / 4).max(16);
    let box_h = (height / 4).max(16);
    let box_x = ((seq * 7) % (width.saturating_sub(box_w).max(1) as u64)) as u32;
    let box_y = ((seq * 3) % (height.saturating_sub(box_h).max(1) as u64)) as u32;
    for y in 0..height {
        for x in 0..width {
            let i = (y * stride + x * 4) as usize;
            let (mut r, mut g, mut b) = (
                (x * 255 / width.max(1)) as u8,
                (y * 255 / height.max(1)) as u8,
                128u8,
            );
            if x >= box_x && x < box_x + box_w && y >= box_y && y < box_y + box_h {
                // 窗口区:文字状黑白条纹。
                let v = if (y / 3) % 2 == 0 { 240 } else { 30 };
                r = v;
                g = v;
                b = v;
            }
            data[i] = b;
            data[i + 1] = g;
            data[i + 2] = r;
            data[i + 3] = 255;
        }
    }
    CapturedFrame {
        display_id: 0,
        width,
        height,
        stride,
        format: PixelFormat::Bgra8888,
        timestamp_ms: seq as i64 * 33,
        sequence: seq,
        changed_permille: 200,
        data,
    }
}

// ---------------------------------------------------------------------
// 色彩转换 BGRA/RGBA/NV12 -> I420(BT.601 limited)
// ---------------------------------------------------------------------

fn convert_to_i420(frame: &CapturedFrame, img: *mut Image) -> Result<()> {
    let (planes, strides) = unsafe {
        let mut planes = [std::ptr::null_mut::<u8>(); 4];
        let mut strides = [0i32; 4];
        for i in 0..4 {
            planes[i] = read_ptr(img, img_off::PLANES + i * 8);
            strides[i] = read_i32(img, img_off::STRIDE + i * 4);
        }
        (planes, strides)
    };
    if planes[0].is_null() || planes[1].is_null() || planes[2].is_null() {
        return Err(Error::Io("libvpx image planes null".into()));
    }
    let coded_w = frame.width + (frame.width & 1);
    let coded_h = frame.height + (frame.height & 1);
    // 取源像素 RGB(奇数边边缘复制)。
    let src_rgb = |x: u32, y: u32| -> (i32, i32, i32) {
        let sx = x.min(frame.width - 1);
        let sy = y.min(frame.height - 1);
        match frame.format {
            PixelFormat::Bgra8888 | PixelFormat::Rgba8888 => {
                let i = (sy * frame.stride + sx * 4) as usize;
                let (a, b) = (frame.data[i] as i32, frame.data[i + 2] as i32);
                let g = frame.data[i + 1] as i32;
                if frame.format == PixelFormat::Bgra8888 {
                    (b, g, a)
                } else {
                    (a, g, b)
                }
            }
            PixelFormat::Nv12 => {
                // NV12 直转在下方单独处理,这里不走。
                (0, 0, 0)
            }
        }
    };
    unsafe {
        if frame.format == PixelFormat::Nv12 {
            // Y 平面逐行拷贝(边缘复制),UV 交织拆分。
            for y in 0..coded_h {
                let sy = y.min(frame.height - 1);
                let src = frame.data.as_ptr().add((sy * frame.stride) as usize);
                let dst = planes[0].add((y as i32 * strides[0]) as usize);
                std::ptr::copy_nonoverlapping(src, dst, frame.width as usize);
                if coded_w > frame.width {
                    *dst.add(frame.width as usize) = *src.add(frame.width as usize - 1);
                }
            }
            let uv_base = (frame.stride * frame.height) as usize;
            for y in 0..coded_h / 2 {
                let sy = (y * 2).min(frame.height - 1) / 2;
                let src = frame
                    .data
                    .as_ptr()
                    .add(uv_base + (sy * frame.stride) as usize);
                let du = planes[1].add((y as i32 * strides[1]) as usize);
                let dv = planes[2].add((y as i32 * strides[2]) as usize);
                for x in 0..coded_w / 2 {
                    let sx = (x * 2).min(frame.width - 1);
                    *du.add(x as usize) = *src.add(sx as usize);
                    *dv.add(x as usize) = *src.add(sx as usize + 1);
                }
            }
            return Ok(());
        }
        for y in 0..coded_h {
            let dst_y = planes[0].add((y as i32 * strides[0]) as usize);
            for x in 0..coded_w {
                let (r, g, b) = src_rgb(x, y);
                let yy = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
                *dst_y.add(x as usize) = yy.clamp(0, 255) as u8;
            }
            if y % 2 == 0 {
                let cy = y / 2;
                let dst_u = planes[1].add((cy as i32 * strides[1]) as usize);
                let dst_v = planes[2].add((cy as i32 * strides[2]) as usize);
                for x in (0..coded_w).step_by(2) {
                    // 2x2 平均后转色度。
                    let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
                    for dy in 0..2 {
                        for dx in 0..2 {
                            let (pr, pg, pb) = src_rgb(x + dx, y + dy);
                            r += pr;
                            g += pg;
                            b += pb;
                        }
                    }
                    r /= 4;
                    g /= 4;
                    b /= 4;
                    let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                    let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                    *dst_u.add((x / 2) as usize) = u.clamp(0, 255) as u8;
                    *dst_v.add((x / 2) as usize) = v.clamp(0, 255) as u8;
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------
// 解码器
// ---------------------------------------------------------------------

/// 解码后一帧 I420(紧凑平面,无 stride 填充)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl DecodedFrame {
    /// I420(BT.601 limited)→ BGRA8888,供渲染/像素校验。
    pub fn to_bgra(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![0u8; w * h * 4];
        for yy in 0..h {
            for xx in 0..w {
                let c = self.y[yy * w + xx] as i32 - 16;
                let d = self.u[(yy / 2) * (w / 2) + xx / 2] as i32 - 128;
                let e = self.v[(yy / 2) * (w / 2) + xx / 2] as i32 - 128;
                let r = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
                let g = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
                let b = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
                let i = (yy * w + xx) * 4;
                out[i] = b;
                out[i + 1] = g;
                out[i + 2] = r;
                out[i + 3] = 255;
            }
        }
        out
    }
}

/// libvpx VP8/VP9 软解码器。喂完整帧码流(信封载荷或
/// RTP depacketize 重组结果),吐 I420 帧。
pub struct VpxDecoder {
    lib: Arc<Lib>,
    codec: VideoCodec,
    ctx: CtxBuf,
    frames_decoded: u64,
}

unsafe impl Send for VpxDecoder {}

impl VpxDecoder {
    pub fn new(codec: VideoCodec) -> Result<Self> {
        let lib = lib().ok_or_else(|| {
            Error::Io("libvpx not available (not bundled and no system libvpx)".into())
        })?;
        let iface = lib.dx_iface(codec)?;
        let mut last_err = VPX_CODEC_ABI_MISMATCH;
        for &abi in DEC_ABI_CANDIDATES {
            let mut ctx: CtxBuf = Box::new([0u64; 16]);
            let err = unsafe {
                (lib.dec_init_ver)(
                    ctx.as_mut_ptr() as *mut CodecCtx,
                    iface,
                    std::ptr::null(),
                    0,
                    abi,
                )
            };
            if err == VPX_CODEC_OK {
                return Ok(VpxDecoder {
                    lib,
                    codec,
                    ctx,
                    frames_decoded: 0,
                });
            }
            last_err = err;
            if err != VPX_CODEC_ABI_MISMATCH {
                break;
            }
        }
        Err(Error::Io(format!(
            "libvpx dec_init {}: {} ({last_err})",
            codec.as_str(),
            lib.err_string(last_err)
        )))
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }
    pub fn frames_decoded(&self) -> u64 {
        self.frames_decoded
    }

    /// 解码一帧码流。返回 0..n 个画面(VP9 超帧可多于
    /// 一个;丢帧/参考缺失时可能为 0,调用方应请求关键帧)。
    /// 码流损坏返回 Err(详细原因),不静默吞。
    pub fn decode(&mut self, payload: &[u8]) -> Result<Vec<DecodedFrame>> {
        if payload.is_empty() {
            return Err(Error::Arg("empty bitstream payload"));
        }
        let ctx = self.ctx.as_mut_ptr() as *mut CodecCtx;
        let err = unsafe {
            (self.lib.decode)(
                ctx,
                payload.as_ptr(),
                payload.len() as c_uint,
                std::ptr::null_mut(),
                0,
            )
        };
        self.lib.check("decode", err)?;
        let mut out = Vec::new();
        let mut iter: *const c_void = std::ptr::null();
        loop {
            let img = unsafe { (self.lib.get_frame)(ctx, &mut iter) };
            if img.is_null() {
                break;
            }
            let frame = unsafe { copy_image(img)? };
            self.frames_decoded += 1;
            out.push(frame);
        }
        Ok(out)
    }
}

impl Drop for VpxDecoder {
    fn drop(&mut self) {
        unsafe { (self.lib.destroy)(self.ctx.as_mut_ptr() as *mut CodecCtx) };
    }
}

unsafe fn copy_image(img: *mut Image) -> Result<DecodedFrame> {
    let fmt = read_i32(img, img_off::FMT);
    // 只接受 8-bit I420(我们编码的 profile 0 口径);
    // 其它格式(如 I422/high-bitdepth)明确报错,不误读。
    if fmt != VPX_IMG_FMT_I420 {
        return Err(Error::Io(format!(
            "libvpx decoded unexpected image format {fmt} (expected I420 {VPX_IMG_FMT_I420})"
        )));
    }
    let w = read_u32(img, img_off::D_W);
    let h = read_u32(img, img_off::D_H);
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err(Error::Io(format!("libvpx decoded bad dimensions {w}x{h}")));
    }
    let mut planes = [std::ptr::null_mut::<u8>(); 3];
    let mut strides = [0i32; 3];
    for i in 0..3 {
        planes[i] = read_ptr(img, img_off::PLANES + i * 8);
        strides[i] = read_i32(img, img_off::STRIDE + i * 4);
        if planes[i].is_null() || strides[i] <= 0 {
            return Err(Error::Io("libvpx decoded image plane null".into()));
        }
    }
    let copy_plane = |plane: *mut u8, stride: i32, pw: u32, ph: u32| -> Vec<u8> {
        let mut out = vec![0u8; (pw * ph) as usize];
        for y in 0..ph {
            let src = plane.add((y as i32 * stride) as usize);
            let dst = out.as_mut_ptr().add((y * pw) as usize);
            std::ptr::copy_nonoverlapping(src, dst, pw as usize);
        }
        out
    };
    Ok(DecodedFrame {
        width: w,
        height: h,
        y: copy_plane(planes[0], strides[0], w, h),
        u: copy_plane(planes[1], strides[1], w / 2, h / 2),
        v: copy_plane(planes[2], strides[2], w / 2, h / 2),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(codec: VideoCodec, w: u32, h: u32, fps: u32) -> QosPolicy {
        QosPolicy {
            bitrate_bps: llcore::remote_media::VideoQos::ceiling_bps(codec, w, h, fps) / 2,
            fps,
            scale_divisor: 1,
            force_keyframe: false,
        }
    }

    /// 无 libvpx 的机器上跳过(探针语义);本机有库则真跑。
    fn require_lib() -> bool {
        match probe() {
            Some(info) => {
                eprintln!("libvpx {} ({:#x})", info.version_str, info.version);
                true
            }
            None => {
                eprintln!("libvpx unavailable, skipping vpx tests");
                false
            }
        }
    }

    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        let n = a.len().min(b.len());
        let sum: u64 = (0..n)
            .map(|i| (a[i] as i32 - b[i] as i32).unsigned_abs() as u64)
            .sum();
        sum as f64 / n.max(1) as f64
    }

    #[test]
    fn vp8_vp9_encode_decode_roundtrip() {
        if !require_lib() {
            return;
        }
        for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
            let (w, h, fps) = (640u32, 480u32, 30u32);
            let mut enc = VpxEncoder::new(codec).unwrap();
            let mut dec = VpxDecoder::new(codec).unwrap();
            let pol = policy(codec, w, h, fps);
            let mut total_bytes = 0usize;
            let mut decoded = 0usize;
            let started = Instant::now();
            for seq in 1..=30u64 {
                let frame = synthetic_desktop_frame(w, h, seq);
                let encoded = enc
                    .encode(&frame, &pol, seq == 1)
                    .unwrap()
                    .expect("lag=0 encoder must emit per frame");
                assert_eq!(encoded.payload_kind, PayloadKind::Bitstream(codec));
                assert_eq!((encoded.width, encoded.height), (w, h));
                if seq == 1 {
                    assert!(encoded.keyframe, "first frame must be keyframe");
                    // VP8 关键帧魔数 9d 01 2a 在帧头偏移 3。
                    if codec == VideoCodec::Vp8 {
                        assert_eq!(&encoded.payload[3..6], &[0x9d, 0x01, 0x2a]);
                    }
                }
                total_bytes += encoded.payload.len();
                let frames = dec.decode(&encoded.payload).unwrap();
                assert_eq!(frames.len(), 1, "seq {seq} decode count");
                let df = &frames[0];
                assert_eq!((df.width, df.height), (w, h));
                // 像素校验:解码 BGRA 与源帧平均绝对差应很小
                // (有损编码 + 色彩转换,阈值留足余量但能抓
                // 通道错位/stride 错误这类大错)。
                let mad = mean_abs_diff(&df.to_bgra(), &frame.data);
                assert!(mad < 12.0, "{codec:?} seq {seq} MAD {mad:.2} too large");
                decoded += 1;
            }
            let elapsed = started.elapsed();
            eprintln!(
                "{codec:?} 640x480 30f: {}B total, avg {}B/f, {:.0}kbps@30fps, enc+dec {:.1}ms/f",
                total_bytes,
                total_bytes / 30,
                total_bytes as f64 * 8.0 * 30.0 / 30.0 / 1000.0,
                elapsed.as_millis() as f64 / 30.0
            );
            assert_eq!(decoded, 30);
            assert_eq!(enc.frames_encoded(), 30);
            assert_eq!(dec.frames_decoded(), 30);
        }
    }

    #[test]
    fn odd_dimensions_and_resize_and_bitrate_change() {
        if !require_lib() {
            return;
        }
        let mut enc = VpxEncoder::new(VideoCodec::Vp8).unwrap();
        let mut dec = VpxDecoder::new(VideoCodec::Vp8).unwrap();
        // 奇数尺寸:编码取偶,解码尺寸为编码尺寸。
        let frame = synthetic_desktop_frame(641, 481, 1);
        let encoded = enc
            .encode(&frame, &policy(VideoCodec::Vp8, 641, 481, 30), true)
            .unwrap()
            .unwrap();
        assert_eq!((encoded.width, encoded.height), (642, 482));
        let frames = dec.decode(&encoded.payload).unwrap();
        assert_eq!((frames[0].width, frames[0].height), (642, 482));
        // 分辨率变化:自动重建 + 关键帧。
        let frame = synthetic_desktop_frame(320, 240, 2);
        let mut pol = policy(VideoCodec::Vp8, 320, 240, 30);
        let encoded = enc.encode(&frame, &pol, false).unwrap().unwrap();
        assert!(encoded.keyframe, "resize must force keyframe");
        assert_eq!(dec.decode(&encoded.payload).unwrap()[0].width, 320);
        // 码率/帧率在线调整不报错且继续出帧。
        pol.bitrate_bps = 300_000;
        pol.fps = 15;
        for seq in 3..=8u64 {
            let frame = synthetic_desktop_frame(320, 240, seq);
            let encoded = enc.encode(&frame, &pol, false).unwrap().unwrap();
            assert_eq!(dec.decode(&encoded.payload).unwrap().len(), 1);
        }
        assert!(enc.set_bitrate_bps(1_000_000));
        assert!(enc.set_fps(30));
        assert!(!enc.set_bitrate_bps(0));
    }

    #[test]
    fn fallback_chain_uses_real_vpx_soft_tier() {
        if !require_lib() {
            return;
        }
        // 链:硬 H264(无实例)→ 软 VP9 → 软 VP8。
        // build 应跳过硬档,首帧即真 VP9 码流且可解码。
        let tier = |codec, hw| NegotiatedCodec {
            codec,
            encode_hw: hw,
            decode_hw: false,
        };
        let chain = vec![
            tier(VideoCodec::H264, true),
            tier(VideoCodec::Vp9, false),
            tier(VideoCodec::Vp8, false),
        ];
        let mut enc = build_fallback_encoder(chain).unwrap();
        assert_eq!(enc.current().codec, VideoCodec::Vp9);
        assert!(!enc.current().encode_hw);
        let frame = synthetic_desktop_frame(640, 480, 1);
        let encoded = enc
            .encode(&frame, &policy(VideoCodec::Vp9, 640, 480, 30), false)
            .unwrap()
            .unwrap();
        assert_eq!(
            encoded.payload_kind,
            PayloadKind::Bitstream(VideoCodec::Vp9)
        );
        assert!(encoded.keyframe);
        let mut dec = VpxDecoder::new(VideoCodec::Vp9).unwrap();
        assert_eq!(dec.decode(&encoded.payload).unwrap().len(), 1);
    }

    #[test]
    fn capabilities_and_perf_gate() {
        if !require_lib() {
            assert!(capabilities().is_empty());
            return;
        }
        let caps = capabilities();
        assert_eq!(caps.len(), 2);
        for (_, s) in &caps {
            assert!(s.encode_sw && s.decode_sw && !s.encode_hw);
            assert!(!s.sw_encode_perf_ok, "perf gate must start unmeasured");
        }
        // 720p30 性能门实测(样本 >=8)。
        for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
            let probe = measure_sw_perf(codec, 1280, 720, 30, 16).unwrap();
            eprintln!(
                "{codec:?} 720p30 perf: {} samples, verdict {:?}",
                probe.sample_count(),
                probe.verdict()
            );
            assert!(probe.sample_count() >= 8);
            assert!(probe.verdict().is_some());
        }
    }

    #[test]
    fn decoder_rejects_garbage() {
        if !require_lib() {
            return;
        }
        let mut dec = VpxDecoder::new(VideoCodec::Vp8).unwrap();
        assert!(dec.decode(&[0xff; 64]).is_err());
        assert!(dec.decode(&[]).is_err());
        assert!(VpxEncoder::new(VideoCodec::H264).is_err());
        assert!(VpxDecoder::new(VideoCodec::Av1).is_err());
    }
}
