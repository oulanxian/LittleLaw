//! transport:gRPC-over-TLS 真实传输层,与 Dart grpc 版(core/lib/src/
//! transport)线协议互通。
//!
//! 线格式与 Dart 侧逐项对齐:
//! - TLS:服务端自签证书(SAN=littlelaw.local),客户端不走系统根,
//!   自定义 verifier 只认对端证书 SHA-256 指纹 pinning;TOFU 模式
//!   接受任意证书并记录观测指纹,供配对流程用 SAS 人工绑定。
//!   TLS 握手签名仍用 rustls ring 后端真验签——指纹对但无私钥的
//!   转发者过不了握手。ALPN 固定 h2,SNI 固定 littlelaw.local
//!   (与 Dart 证书 SAN 一致;dart:io 服务端不按 SNI 选证书)。
//! - HTTP/2 上 gRPC:POST :path=/littlelaw.v1.<Service>/<Method>,
//!   content-type=application/grpc,te=trailers;鉴权 metadata
//!   ll-device-id / ll-token(见 transport/auth.dart)。
//! - 消息帧:1B 压缩标志(恒 0,不协商压缩)+ 4B 大端长度 + protobuf
//!   字节;本层只搬不透明字节,消息编解码归 proto/sync 等上层。
//! - 结尾 trailers:grpc-status / grpc-message(百分号编码);
//!   服务端在发任何消息前结束时走 trailers-only 响应。
//!
//! 并发模型:同步阻塞 API(std 线程 + channel),不引入 tokio。
//! 每条连接一个 driver 线程,用自研轮询 executor 驱动 h2 的
//! futures(非阻塞 socket + WouldBlock 让步 + 1ms 节拍);服务端
//! 每个 call 再起一个 handler 线程跑同步回调,长连接 Channel 的
//! handler 阻塞不拖住同连接的其他 RPC。代价:空闲连接每毫秒醒
//! 一次轮询(有数据进出时立即重轮询,不等节拍),移动端常驻时
//! 应换 mio 式 reactor,见模块尾注。
//!
//! 背压:发送/接收 channel 均有界;接收侧在消息入队后才释放
//! HTTP/2 flow-control 窗口,慢消费者会把背压传回对端。双向流
//! 调用方须并发 send/recv(用 Call::sender() 分出发送句柄),
//! 只发不收会 eventually 被对端窗口堵住——与 Dart Stream 语义一致。

use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::channel::mpsc as fmpsc;
use futures::future::poll_fn;
use futures::stream::{FuturesUnordered, StreamExt};
use futures::FutureExt;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Version};
use rustls::client::danger::{ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
    ServerName, UnixTime,
};
use rustls::{ClientConfig, ClientConnection, ServerConfig, ServerConnection, StreamOwned};

use crate::error::{Error, Result};
use crate::identity::{fingerprint_of_cert_der, pem_decode, Identity};

// ------------------------------------------------------------------ 常量

/// SyncService 双向流(聊天/同步信封长连接)。
pub const PATH_SYNC_CHANNEL: &str = "/littlelaw.v1.SyncService/Channel";
/// PairingService 六个一元 RPC(未配对设备唯一可调的服务)。
pub const PATH_PAIR_REQUEST: &str = "/littlelaw.v1.PairingService/RequestPair";
pub const PATH_PAIR_CONFIRM: &str = "/littlelaw.v1.PairingService/ConfirmPair";
pub const PATH_PAIR_WITH_TAP: &str = "/littlelaw.v1.PairingService/PairWithTap";
pub const PATH_PAIR_DELIVER_ANSWER: &str = "/littlelaw.v1.PairingService/DeliverAnswer";
pub const PATH_PAIR_UNPAIR: &str = "/littlelaw.v1.PairingService/Unpair";
pub const PATH_PAIR_CANCEL: &str = "/littlelaw.v1.PairingService/CancelPair";
/// TransferService:客户端流上传 / 服务端流拉取。
pub const PATH_TRANSFER_SEND_FILE: &str = "/littlelaw.v1.TransferService/SendFile";
pub const PATH_TRANSFER_FETCH_FILE: &str = "/littlelaw.v1.TransferService/FetchFile";

/// 鉴权 metadata 键(与 Dart Auth.metaDeviceId/metaToken 一致)。
pub const META_DEVICE_ID: &str = "ll-device-id";
pub const META_TOKEN: &str = "ll-token";

/// SNI / Dart 自签证书 SAN。
pub const SERVER_NAME: &str = "littlelaw.local";

/// 单条 gRPC 消息上限。FileChunk 单帧 1MiB、信封文件帧 64KiB,
/// 64MiB 留足余量同时挡住恶意长度头撑爆内存。
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// 鉴权 metadata(ll-device-id + ll-token),已配对调用必带。
pub fn auth_metadata(device_id: &str, token: &str) -> Vec<(String, String)> {
    vec![
        (META_DEVICE_ID.to_string(), device_id.to_string()),
        (META_TOKEN.to_string(), token.to_string()),
    ]
}

// ------------------------------------------------------------------ 状态

/// gRPC 状态码(常用子集,数值与 grpc-dart GrpcError 一致)。
pub mod code {
    pub const OK: i32 = 0;
    pub const CANCELLED: i32 = 1;
    pub const UNKNOWN: i32 = 2;
    pub const INVALID_ARGUMENT: i32 = 3;
    pub const DEADLINE_EXCEEDED: i32 = 4;
    pub const NOT_FOUND: i32 = 5;
    pub const ALREADY_EXISTS: i32 = 6;
    pub const PERMISSION_DENIED: i32 = 7;
    pub const RESOURCE_EXHAUSTED: i32 = 8;
    pub const FAILED_PRECONDITION: i32 = 9;
    pub const ABORTED: i32 = 10;
    pub const OUT_OF_RANGE: i32 = 11;
    pub const UNIMPLEMENTED: i32 = 12;
    pub const INTERNAL: i32 = 13;
    pub const UNAVAILABLE: i32 = 14;
    pub const DATA_LOSS: i32 = 15;
    pub const UNAUTHENTICATED: i32 = 16;
}

/// 一次 RPC 的最终状态(来自 trailers 或 trailers-only 响应头)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcStatus {
    pub code: i32,
    pub message: String,
}

impl GrpcStatus {
    pub fn ok() -> Self {
        GrpcStatus {
            code: code::OK,
            message: String::new(),
        }
    }

    pub fn new(code: i32, message: impl Into<String>) -> Self {
        GrpcStatus {
            code,
            message: message.into(),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.code == code::OK
    }
}

impl std::fmt::Display for GrpcStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "grpc status {}: {}", self.code, self.message)
    }
}

// ------------------------------------------------------------ metadata

fn validate_metadata(metadata: &[(String, String)]) -> Result<()> {
    for (k, v) in metadata {
        // HTTP/2 头名须小写 token;伪头与 gRPC 保留头不许调用方冒充。
        if k.is_empty()
            || k.starts_with(':')
            || !k
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
            || matches!(
                k.as_str(),
                "content-type" | "te" | "grpc-status" | "grpc-message" | "grpc-encoding"
            )
        {
            return Err(Error::Arg("invalid metadata key"));
        }
        // 值只允许可见 ASCII + 空格/制表(与 Dart String metadata 对齐;
        // -bin 二进制 metadata 按 base64 文本原样透传,不做编解码)。
        if !v.bytes().all(|b| (0x20..=0x7e).contains(&b) || b == b'\t') {
            return Err(Error::Arg("invalid metadata value"));
        }
    }
    Ok(())
}

fn metadata_to_headers(metadata: &[(String, String)], headers: &mut HeaderMap) {
    for (k, v) in metadata {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.append(name, value);
        }
    }
}

/// 从请求头提取 metadata:去掉伪头(:path 等 http crate 已分离)
/// 与传输层自有头,其余原样交给 handler(含 ll-device-id/ll-token)。
fn headers_to_metadata(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(k, _)| {
            !matches!(
                k.as_str(),
                "content-type" | "te" | "user-agent" | "grpc-encoding" | "grpc-accept-encoding"
            )
        })
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_string(), v.to_string()))
        })
        .collect()
}

/// metadata 查值(键小写精确匹配;重复键取第一个)。
pub fn metadata_get<'a>(metadata: &'a [(String, String)], key: &str) -> Option<&'a str> {
    metadata
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

// ------------------------------------------------------------ gRPC 帧

fn frame_message(msg: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(5 + msg.len());
    out.push(0); // 不压缩
    out.extend_from_slice(&(msg.len() as u32).to_be_bytes());
    out.extend_from_slice(msg);
    Bytes::from(out)
}

/// 增量帧解析器:DATA 块边界与消息边界无关,攒够一帧吐一条。
struct FrameParser {
    buf: Vec<u8>,
}

impl FrameParser {
    fn new() -> Self {
        FrameParser { buf: Vec::new() }
    }

    fn push(&mut self, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            if self.buf.len() < 5 {
                break;
            }
            if self.buf[0] != 0 {
                return Err(Error::Format("compressed grpc message not supported"));
            }
            let len =
                u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
            if len > MAX_MESSAGE_BYTES {
                return Err(Error::Format("grpc message too large"));
            }
            if self.buf.len() < 5 + len {
                break;
            }
            out.push(self.buf[5..5 + len].to_vec());
            self.buf.drain(..5 + len);
        }
        Ok(out)
    }

    fn finish(&self) -> Result<()> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(Error::Format("truncated grpc message frame"))
        }
    }
}

/// grpc-message 百分号编码:非可见 ASCII 与 '%' 本身转 %XX。
fn encode_grpc_message(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    for &b in message.as_bytes() {
        if (0x20..=0x7e).contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode_grpc_message(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex_pair = if bytes[i] == b'%' && i + 2 < bytes.len() {
            match (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                (Some(hi), Some(lo)) => Some(hi * 16 + lo),
                _ => None,
            }
        } else {
            None
        };
        if let Some(byte) = hex_pair {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn status_from_headers(headers: &HeaderMap) -> Option<GrpcStatus> {
    let code = headers.get("grpc-status")?.to_str().ok()?.parse().ok()?;
    let message = headers
        .get("grpc-message")
        .and_then(|v| v.to_str().ok())
        .map(decode_grpc_message)
        .unwrap_or_default();
    Some(GrpcStatus { code, message })
}

fn status_trailers(status: &GrpcStatus) -> HeaderMap {
    let mut map = HeaderMap::new();
    map.insert(
        "grpc-status",
        HeaderValue::from_str(&status.code.to_string()).unwrap(),
    );
    if !status.message.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&encode_grpc_message(&status.message)) {
            map.insert("grpc-message", v);
        }
    }
    map
}

// ------------------------------------------------------------ 执行器
//
// h2 是 futures 风格的异步库;本层对外是同步阻塞 API,靠这个最小
// 轮询 executor 驱动:无条件重轮询根 future,waker 只是占位
// (channel/h2 内部的唤醒注册因此不需要真 reactor)。IO 进度由
// TlsIo 的字节计数感知——有进出立即重轮询,无进度睡 1ms 节拍,
// 避免空转烧 CPU。shutdown 标志由 driver 内的 TickFuture 周期
// 检查(见下)。

struct NoopWake;

impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}

fn drive<F: Future>(fut: F, progress: &AtomicU64) -> F::Output {
    let waker = Waker::from(Arc::new(NoopWake));
    let mut cx = Context::from_waker(&waker);
    let mut fut = Box::pin(fut);
    let mut last_progress = progress.load(Ordering::Relaxed);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => {
                let now = progress.load(Ordering::Relaxed);
                if now == last_progress {
                    std::thread::sleep(Duration::from_millis(1));
                } else {
                    last_progress = now;
                }
            }
        }
    }
}

/// 节拍 future:第一次 poll 返回 Pending(让根 future 把控制权还给
/// executor 睡一拍),第二次返回 Ready。driver 循环靠它周期性醒来
/// 检查 shutdown 标志——否则空闲连接的 select 永远 Pending,
/// 关停信号无人消费。
#[derive(Default)]
struct Tick {
    polled: bool,
}

impl Future for Tick {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.polled {
            self.polled = false;
            Poll::Ready(())
        } else {
            self.polled = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

// ------------------------------------------------------------ TLS IO

/// rustls StreamOwned 到 h2 所需 IO trait(tokio::io,仅 trait
/// 定义,无运行时)的适配。socket 须已设非阻塞;WouldBlock 转
/// Pending(下个节拍重轮询)。
struct TlsIo<C> {
    stream: StreamOwned<C, TcpStream>,
    progress: Arc<AtomicU64>,
}

impl<C, S> tokio::io::AsyncRead for TlsIo<C>
where
    C: DerefMut + Deref<Target = rustls::ConnectionCommon<S>> + Unpin,
    S: rustls::SideData,
{
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let unfilled = buf.initialize_unfilled();
        match this.stream.read(unfilled) {
            Ok(n) => {
                if n > 0 {
                    this.progress.fetch_add(n as u64, Ordering::Relaxed);
                }
                buf.advance(n);
                Poll::Ready(Ok(()))
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            // 对端直接关 TCP 而不发 close_notify:TLS 层报 UnexpectedEof,
            // 对 gRPC 而言等价于连接结束,按 EOF 处理(未完成的 call
            // 由 h2 以流错误收尾)。
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Poll::Ready(Ok(())),
            Err(e) => Poll::Ready(Err(e)),
        }
    }
}

impl<C, S> tokio::io::AsyncWrite for TlsIo<C>
where
    C: DerefMut + Deref<Target = rustls::ConnectionCommon<S>> + Unpin,
    S: rustls::SideData,
{
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match this.stream.write(buf) {
            Ok(n) => {
                if n > 0 {
                    this.progress.fetch_add(n as u64, Ordering::Relaxed);
                }
                Poll::Ready(Ok(n))
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Err(e) => Poll::Ready(Err(e)),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut().stream.flush() {
            Ok(()) => Poll::Ready(Ok(())),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Err(e) => Poll::Ready(Err(e)),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.stream.conn.send_close_notify();
        let _ = this.stream.flush();
        let _ = this.stream.sock.shutdown(std::net::Shutdown::Both);
        Poll::Ready(Ok(()))
    }
}

// ------------------------------------------------------------ TLS 配置

/// 指纹 pinning verifier:不查系统根、不查有效期/SAN,只认
/// SHA-256(cert DER) 指纹(pinned 模式)或记录观测值(TOFU)。
/// 握手签名验证走 ring 真验,保证对端持有证书私钥。
#[derive(Debug)]
struct PinVerifier {
    pinned: Option<String>,
    observed: Arc<Mutex<Option<String>>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fingerprint = fingerprint_of_cert_der(end_entity.as_ref());
        *self.observed.lock().unwrap() = Some(fingerprint.clone());
        let pin_ok = match &self.pinned {
            Some(pinned) => constant_time_eq(&fingerprint, &pinned.to_ascii_lowercase()),
            None => true,
        };
        if !pin_ok {
            return Err(rustls::Error::General(
                "peer certificate fingerprint pinning failed".to_string(),
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// llcore 以静态库嵌入 Swift/Qt 等宿主时 Rust 的 lang_start
/// 不会运行,SIGPIPE 保持宿主默认处置:向已关闭的对端 socket
/// 写数据会以 SIGPIPE 杀掉整个 App(Swift 宿主不忽略它,
/// Dart/Java 宿主则忽略)。真机配对时对端先关连接、本端再写
/// SETTINGS/HEADERS 就会中招。首次建连/起服时显式忽略,
/// 让写失败以 BrokenPipe 错误正常上抛。
fn ignore_sigpipe_once() {
    #[cfg(unix)]
    {
        use std::sync::Once;
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            extern "C" {
                fn signal(signum: i32, handler: usize) -> usize;
            }
            // SIGPIPE=13(Linux/Darwin/Android 一致),SIG_IGN=1。
            unsafe {
                signal(13, 1);
            }
        });
    }
}

fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    // ring 后端无后量子 kx 组(rustls 因此标 deprecated);对端是
    // Dart BoringSSL,经典 X25519/P-256 组足够,不为 PQ 换后端。
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

fn client_config(
    pinned: Option<String>,
    observed: Arc<Mutex<Option<String>>>,
) -> Result<Arc<ClientConfig>> {
    let provider = crypto_provider();
    let verifier = Arc::new(PinVerifier {
        pinned,
        observed,
        provider: provider.clone(),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| Error::Io(format!("tls config: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(config))
}

/// 本机 identity 证书/私钥 PEM → 服务端 TLS 配置(无客户端证书,
/// 调用方身份靠 ll-token metadata,与 Dart serveEngine 一致)。
/// 私钥接受 SEC1(EC PRIVATE KEY,identity 产物)与 PKCS#8/PKCS#1。
fn server_config(cert_pem: &str, key_pem: &str) -> Result<Arc<ServerConfig>> {
    let cert_der = pem_decode(cert_pem)?;
    let key_der = pem_decode(key_pem)?;
    let key: PrivateKeyDer<'static> = if key_pem.contains("BEGIN EC PRIVATE KEY") {
        PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(crate::identity::sec1_for_tls(key_der)?))
    } else if key_pem.contains("BEGIN RSA PRIVATE KEY") {
        PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(key_der))
    } else if key_pem.contains("BEGIN PRIVATE KEY") {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der))
    } else {
        return Err(Error::Format("unrecognized private key PEM label"));
    };
    let mut config = ServerConfig::builder_with_provider(crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| Error::Io(format!("tls config: {e}")))?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert_der)], key)
        .map_err(|e| Error::Io(format!("tls certificate/key rejected: {e}")))?;
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(config))
}

#[test]
fn tls_loads_leading_zero_identity() {
    use crate::identity::{build_cert_der, cert_pem_encode, key_pem_encode};

    let mut scalar = [0x11; 32];
    scalar[0] = 0;
    let cert = cert_pem_encode(&build_cert_der(&scalar, "tls-test", 1, 1_700_000_000).unwrap());
    let key = key_pem_encode(&scalar).unwrap();
    server_config(&cert, &key).expect("fixed-width SEC1 identity must load");
    let other_key = key_pem_encode(&[0x22; 32]).unwrap();
    assert!(server_config(&cert, &other_key).is_err());
}

/// 阻塞完成 TLS 握手(socket 此时为阻塞模式且已设超时),
/// 成功后切非阻塞交给 driver。ALPN 不是 h2 直接拒绝——
/// 对端不是 gRPC 服务时早失败比在 h2 层报怪错清楚。
fn finish_handshake<C, S>(mut conn: C, mut sock: TcpStream) -> Result<TlsIo<C>>
where
    C: DerefMut + Deref<Target = rustls::ConnectionCommon<S>>,
    S: rustls::SideData,
{
    loop {
        match conn.complete_io(&mut sock) {
            Ok(_) if !conn.is_handshaking() => break,
            Ok(_) => continue,
            // Darwin 上 accept 出的 socket 继承 listener 的
            // O_NONBLOCK(Linux 不继承),握手首读即 WouldBlock;
            // 曾因此在 iOS/macOS 双端一接连接就关、客户端只报
            // tls handshake reset,而 Linux 双引擎测试全过。
            // serve_connection 已显式切回阻塞,这里再兜底重试,
            // 任何平台的非阻塞残留都不再误杀握手。
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            Err(e) => return Err(map_tls_io_error(e)),
        }
    }
    if conn.alpn_protocol() != Some(b"h2".as_slice()) {
        return Err(Error::Io(
            "peer did not negotiate ALPN h2 (not a grpc endpoint?)".to_string(),
        ));
    }
    // 切非阻塞前清掉握手期读/写超时:Darwin 上 SO_RCVTIMEO/
    // SO_SNDTIMEO 与 O_NONBLOCK 并存时 recv/send 语义与 Linux
    // 不同(可能阻塞至超时或误报 TimedOut),driver 的轮询模型
    // 只认 WouldBlock。清超时后两平台行为一致。
    sock.set_read_timeout(None).ok();
    sock.set_write_timeout(None).ok();
    sock.set_nonblocking(true)?;
    sock.set_nodelay(true).ok();
    Ok(TlsIo {
        stream: StreamOwned::new(conn, sock),
        progress: Arc::new(AtomicU64::new(0)),
    })
}

fn map_tls_io_error(e: io::Error) -> Error {
    let msg = e.to_string();
    if msg.contains("fingerprint pinning failed") {
        // 指纹不符 = 对端身份不符,映射 Auth(-2),上层据此区分
        // "连不上"与"连上了但不是配对的那台"。
        Error::Auth
    } else {
        Error::Io(format!("tls handshake: {msg}"))
    }
}

/// h2 builder 公共参数:窗口放大到能吞 1MiB FileChunk 帧而不必
/// 等多轮 WINDOW_UPDATE;帧大小 1MiB 减少分片。
fn tune_h2_client(builder: &mut h2::client::Builder) {
    builder
        .initial_window_size(4 * 1024 * 1024)
        .initial_connection_window_size(16 * 1024 * 1024)
        .max_frame_size(1024 * 1024)
        .max_send_buffer_size(16 * 1024 * 1024);
}

fn tune_h2_server(builder: &mut h2::server::Builder) {
    builder
        .initial_window_size(4 * 1024 * 1024)
        .initial_connection_window_size(16 * 1024 * 1024)
        .max_frame_size(1024 * 1024)
        .max_send_buffer_size(16 * 1024 * 1024);
}

/// h2 PING 保活:配对 RPC 要等对方用户批准(最长 60s),同步
/// 长连接平时也空闲;热点 AP/NAT 的空闲回收会在无流量时
/// 静默掐掉 TCP,表现为对端无故关连接、客户端只报
/// "connection closed before grpc status"。每 10s 发一帧
/// PING 保住映射并让半开连接尽早暴露。pong 未回时不叠发。
struct Keepalive {
    ping_pong: Option<h2::PingPong>,
    next_ping: Instant,
    pending: bool,
}

impl Keepalive {
    fn new(ping_pong: Option<h2::PingPong>) -> Self {
        Keepalive {
            ping_pong,
            next_ping: Instant::now() + Duration::from_secs(10),
            pending: false,
        }
    }

    fn tick(&mut self) {
        let Some(ping_pong) = &mut self.ping_pong else {
            return;
        };
        if self.pending {
            let waker = Waker::from(Arc::new(NoopWake));
            let mut cx = Context::from_waker(&waker);
            match ping_pong.poll_pong(&mut cx) {
                Poll::Ready(_) => self.pending = false,
                Poll::Pending => return,
            }
        }
        if Instant::now() >= self.next_ping {
            self.next_ping = Instant::now() + Duration::from_secs(10);
            if ping_pong.send_ping(h2::Ping::opaque()).is_ok() {
                self.pending = true;
            }
        }
    }
}

// ------------------------------------------------------------------ 客户端

/// 客户端连接选项。
#[derive(Debug, Clone)]
pub struct ClientOptions {
    /// 已配对对端的证书指纹(hex);None = TOFU(仅配对服务可用,
    /// 观测指纹经 Client::observed_fingerprint 取回做 SAS 核对)。
    pub pinned_fingerprint: Option<String>,
    /// TCP 连接 + TLS 握手总超时。
    pub connect_timeout: Duration,
    /// SNI(默认 littlelaw.local,与 Dart 证书 SAN 一致)。
    pub server_name: String,
}

impl Default for ClientOptions {
    fn default() -> Self {
        ClientOptions {
            pinned_fingerprint: None,
            connect_timeout: Duration::from_secs(10),
            server_name: SERVER_NAME.to_string(),
        }
    }
}

/// 到一台对端的 gRPC 连接(一条 TLS/HTTP2 连接,多 call 复用)。
/// 丢弃或 shutdown() 会中止所有在飞 call;长连接 Channel 在用时
/// 须保持 Client 存活。
pub struct Client {
    new_calls: Option<fmpsc::Sender<NewCall>>,
    observed_fingerprint: String,
    authority: String,
    shutdown: Arc<AtomicBool>,
    driver: Option<JoinHandle<()>>,
    /// driver 退出原因(h2 握手失败/连接错误)。此前 driver
    /// 静默退出,排队与在飞 call 只拿到无原因的
    /// "connection closed before grpc status",真机无从排查;
    /// 现在 recv/call 断开时把具体原因带出来。
    driver_error: Arc<Mutex<Option<String>>>,
}

struct NewCall {
    path: String,
    metadata: Vec<(String, String)>,
    outgoing: fmpsc::Receiver<OutMsg>,
    events: mpsc::SyncSender<CallEvent>,
}

enum OutMsg {
    Data(Vec<u8>),
    Finish,
}

enum CallEvent {
    Message(Vec<u8>),
    End(GrpcStatus),
    Failed(String),
}

/// Call::recv 的返回值:一条响应消息,或流结束(带最终状态)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recv {
    Message(Vec<u8>),
    End(GrpcStatus),
}

impl Client {
    /// 连接对端。pinned 为已配对指纹;None 为 TOFU。
    /// 指纹不符返回 Error::Auth,连不上/握手失败返回 Error::Io。
    pub fn connect(addr: SocketAddr, pinned_fingerprint: Option<&str>) -> Result<Client> {
        Self::connect_with(
            addr,
            ClientOptions {
                pinned_fingerprint: pinned_fingerprint.map(str::to_string),
                ..ClientOptions::default()
            },
        )
    }

    pub fn connect_with(addr: SocketAddr, options: ClientOptions) -> Result<Client> {
        Self::connect_inner(addr, addr.to_string(), options)
    }

    /// 按 host:port 连接(host 可为 IP 或域名,逐个尝试解析结果)。
    /// :authority 用 host:port 原样,与 Dart ClientChannel 一致。
    pub fn connect_host(host: &str, port: u16, pinned_fingerprint: Option<&str>) -> Result<Client> {
        let options = ClientOptions {
            pinned_fingerprint: pinned_fingerprint.map(str::to_string),
            ..ClientOptions::default()
        };
        let authority = format!("{host}:{port}");
        let addrs: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map_err(|e| Error::Io(format!("resolve {authority}: {e}")))?
            .collect();
        if addrs.is_empty() {
            return Err(Error::Io(format!("resolve {authority}: no addresses")));
        }
        let mut last_err = None;
        for addr in addrs {
            match Self::connect_inner(addr, authority.clone(), options.clone()) {
                Ok(client) => return Ok(client),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap())
    }

    fn connect_inner(
        addr: SocketAddr,
        authority: String,
        options: ClientOptions,
    ) -> Result<Client> {
        ignore_sigpipe_once();
        let sock = TcpStream::connect_timeout(&addr, options.connect_timeout)
            .map_err(|e| Error::Io(format!("connect {addr}: {e}")))?;
        sock.set_read_timeout(Some(options.connect_timeout)).ok();
        sock.set_write_timeout(Some(options.connect_timeout)).ok();
        sock.set_nodelay(true).ok();

        let observed = Arc::new(Mutex::new(None));
        let config = client_config(options.pinned_fingerprint.clone(), observed.clone())?;
        let server_name = ServerName::try_from(options.server_name.clone())
            .map_err(|_| Error::Arg("invalid server_name"))?;
        let conn = ClientConnection::new(config, server_name)
            .map_err(|e| Error::Io(format!("tls client: {e}")))?;
        let io = finish_handshake(conn, sock)?;
        let observed_fingerprint = observed
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| Error::Io("tls handshake without peer certificate".into()))?;

        let (tx, rx) = fmpsc::channel::<NewCall>(64);
        let shutdown = Arc::new(AtomicBool::new(false));
        let progress = io.progress.clone();
        let driver_shutdown = shutdown.clone();
        let driver_authority = authority.clone();
        let driver_error = Arc::new(Mutex::new(None));
        let driver_error2 = driver_error.clone();
        let driver = std::thread::Builder::new()
            .name("llcore-transport-client".into())
            .spawn(move || {
                drive(
                    client_driver(io, driver_authority, rx, driver_shutdown, driver_error2),
                    &progress,
                )
            })
            .map_err(|e| Error::Io(format!("spawn client driver: {e}")))?;

        Ok(Client {
            new_calls: Some(tx),
            observed_fingerprint,
            authority,
            shutdown,
            driver: Some(driver),
            driver_error,
        })
    }

    /// 握手时观测到的对端证书指纹(pinned 模式下等于 pinned 值;
    /// TOFU 模式供配对 SAS 核对)。
    pub fn observed_fingerprint(&self) -> &str {
        &self.observed_fingerprint
    }

    pub fn authority(&self) -> &str {
        &self.authority
    }

    /// 发起一次 RPC(双向流/客户端流/服务端流/一元共用同一接口):
    /// 路径 + metadata 进,Call 上 send 请求消息流、recv 响应消息流,
    /// 流尾以 Recv::End(GrpcStatus) 收束。请求头立即发出,
    /// 消息可随后逐条 send;一元 RPC 发一条后 finish_send。
    pub fn call(&self, path: &str, metadata: &[(String, String)]) -> Result<Call> {
        if !path.starts_with('/') || path.len() < 2 {
            return Err(Error::Arg("grpc path must look like /pkg.Service/Method"));
        }
        validate_metadata(metadata)?;
        let (out_tx, out_rx) = fmpsc::channel::<OutMsg>(64);
        let (event_tx, event_rx) = mpsc::sync_channel::<CallEvent>(64);
        let new_call = NewCall {
            path: path.to_string(),
            metadata: metadata.to_vec(),
            outgoing: out_rx,
            events: event_tx,
        };
        let mut sender = self
            .new_calls
            .clone()
            .ok_or_else(|| Error::Io("client is shut down".into()))?;
        // driver 每毫秒轮询消费,队列满只会是 driver 已死;短暂重试
        // 后按连接已断报错,不无限阻塞调用方。
        let mut pending = new_call;
        for _ in 0..200 {
            match sender.try_send(pending) {
                Ok(()) => {
                    return Ok(Call {
                        outgoing: Some(out_tx),
                        events: event_rx,
                        driver_error: self.driver_error.clone(),
                    })
                }
                Err(e) if e.is_full() => {
                    pending = e.into_inner();
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => {
                    return Err(Error::Io(
                        self.driver_error
                            .lock()
                            .unwrap()
                            .clone()
                            .unwrap_or_else(|| "connection closed".into()),
                    ))
                }
            }
        }
        Err(Error::Io("connection driver not accepting calls".into()))
    }

    /// 一元 RPC 便捷封装:发一条请求、半关、收第一条响应与状态。
    /// 非 OK 状态不转 Error(状态码对配对流程有业务含义),原样返回。
    pub fn call_unary(
        &self,
        path: &str,
        metadata: &[(String, String)],
        request: &[u8],
    ) -> Result<(Vec<u8>, GrpcStatus)> {
        let call = self.call(path, metadata)?;
        call.send(request)?;
        call.finish_send();
        let mut first = Vec::new();
        loop {
            match call.recv()? {
                Recv::Message(msg) => {
                    if first.is_empty() {
                        first = msg;
                    }
                }
                Recv::End(status) => return Ok((first, status)),
            }
        }
    }

    /// 中止所有在飞 call 并关闭连接,等待 driver 线程退出。
    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.new_calls.take();
        if let Some(driver) = self.driver.take() {
            let _ = driver.join();
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

/// 一次在飞 RPC。send/finish_send 与 recv 可分属两个线程
/// (sender() 分出发送句柄);直接 drop Call 等价于取消
/// (RST_STREAM),正常半关请用 finish_send。
pub struct Call {
    outgoing: Option<fmpsc::Sender<OutMsg>>,
    events: mpsc::Receiver<CallEvent>,
    driver_error: Arc<Mutex<Option<String>>>,
}

impl Call {
    fn closed_error(&self) -> Error {
        Error::Io(
            self.driver_error
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "connection closed before grpc status".into()),
        )
    }
}

/// Call 的发送端句柄,可克隆到另一个线程与 recv 并发。
#[derive(Clone)]
pub struct CallSender {
    outgoing: fmpsc::Sender<OutMsg>,
}

impl CallSender {
    /// 排队一条请求消息(阻塞至入队;流已结束/取消返回 Io 错误)。
    pub fn send(&self, msg: &[u8]) -> Result<()> {
        if msg.len() > MAX_MESSAGE_BYTES {
            return Err(Error::Arg("grpc message too large"));
        }
        send_blocking(&self.outgoing, OutMsg::Data(msg.to_vec()))
    }

    /// 半关发送方向(告知对端请求流结束,仍可继续 recv)。
    pub fn finish_send(&self) {
        let _ = send_blocking(&self.outgoing, OutMsg::Finish);
    }
}

fn send_blocking<T>(sender: &fmpsc::Sender<T>, mut item: T) -> Result<()> {
    let mut sender = sender.clone();
    loop {
        match sender.try_send(item) {
            Ok(()) => return Ok(()),
            Err(e) if e.is_full() => {
                item = e.into_inner();
                std::thread::sleep(Duration::from_micros(200));
            }
            Err(_) => return Err(Error::Io("call stream closed".into())),
        }
    }
}

impl Call {
    pub fn sender(&self) -> CallSender {
        CallSender {
            outgoing: self
                .outgoing
                .clone()
                .expect("call sender taken after finish"),
        }
    }

    pub fn send(&self, msg: &[u8]) -> Result<()> {
        match &self.outgoing {
            Some(tx) => CallSender {
                outgoing: tx.clone(),
            }
            .send(msg),
            None => Err(Error::Io("call send side finished".into())),
        }
    }

    /// 半关发送方向;之后 send 返回错误,recv 不受影响。
    pub fn finish_send(&self) {
        if let Some(tx) = &self.outgoing {
            let _ = send_blocking(tx, OutMsg::Finish);
        }
    }

    /// 阻塞收下一条响应消息或流结束状态;End 之后不应再 recv
    /// (返回 Io 错误)。连接中途断开返回 Io 错误,区别于对端
    /// 正常给出的非 OK 状态(那走 Recv::End)。
    pub fn recv(&self) -> Result<Recv> {
        match self.events.recv() {
            Ok(CallEvent::Message(msg)) => Ok(Recv::Message(msg)),
            Ok(CallEvent::End(status)) => Ok(Recv::End(status)),
            Ok(CallEvent::Failed(msg)) => Err(Error::Io(msg)),
            Err(_) => Err(self.closed_error()),
        }
    }

    /// 带超时的 recv:超时返回 Ok(None)。
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<Recv>> {
        match self.events.recv_timeout(timeout) {
            Ok(CallEvent::Message(msg)) => Ok(Some(Recv::Message(msg))),
            Ok(CallEvent::End(status)) => Ok(Some(Recv::End(status))),
            Ok(CallEvent::Failed(msg)) => Err(Error::Io(msg)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(self.closed_error()),
        }
    }

    /// 收完整个响应流(服务端流/一元用)。
    pub fn collect(&self) -> Result<(Vec<Vec<u8>>, GrpcStatus)> {
        let mut out = Vec::new();
        loop {
            match self.recv()? {
                Recv::Message(msg) => out.push(msg),
                Recv::End(status) => return Ok((out, status)),
            }
        }
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        // outgoing 发送端随 Call 一起释放:driver 侧 sender 任务
        // 见 channel 关闭且未 finish_send 即发 RST_STREAM 取消。
        self.outgoing.take();
    }
}

async fn client_driver(
    io: TlsIo<ClientConnection>,
    authority: String,
    mut new_calls: fmpsc::Receiver<NewCall>,
    shutdown: Arc<AtomicBool>,
    driver_error: Arc<Mutex<Option<String>>>,
) {
    let mut builder = h2::client::Builder::new();
    tune_h2_client(&mut builder);
    let (send_request, mut connection) = match builder.handshake(io).await {
        Ok(pair) => pair,
        Err(e) => {
            // 此前静默 return:排队 call 只报无原因的
            // "connection closed before grpc status"。
            let msg = format!("h2 client handshake to {authority} failed: {e}");
            eprintln!("llcore transport: {msg}");
            *driver_error.lock().unwrap() = Some(msg);
            return;
        }
    };
    let mut keepalive = Keepalive::new(connection.ping_pong());
    let mut tasks = FuturesUnordered::new();
    let mut tick = Tick::default();
    let mut accepting = true;
    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        keepalive.tick();
        futures::select_biased! {
            new_call = async {
                if accepting {
                    new_calls.next().await
                } else {
                    futures::future::pending().await
                }
            }.fuse() => {
                match new_call {
                    Some(call) => {
                        tasks.push(client_call(send_request.clone(), authority.clone(), call));
                    }
                    None => {
                        accepting = false;
                        if tasks.is_empty() {
                            break;
                        }
                    }
                }
            }
            _ = async {
                if tasks.is_empty() {
                    futures::future::pending::<()>().await;
                } else {
                    tasks.next().await;
                }
            }.fuse() => {}
            result = (&mut connection).fuse() => {
                // 连接结束/出错:记录具体原因供在飞 call 的
                // recv 带出(对端关连接/GOAWAY/重置各有不同
                // h2 错误,不再一律 generic closed)。
                let msg = match result {
                    Ok(()) => format!(
                        "connection to {authority} closed by peer before grpc status"),
                    Err(e) => format!(
                        "h2 connection to {authority} failed before grpc status: {e}"),
                };
                eprintln!("llcore transport: {msg}");
                *driver_error.lock().unwrap() = Some(msg);
                break;
            }
            _ = (&mut tick).fuse() => {
                if !accepting && tasks.is_empty() {
                    break;
                }
            }
        }
    }
}

async fn client_call(
    send_request: h2::client::SendRequest<Bytes>,
    authority: String,
    call: NewCall,
) {
    let NewCall {
        path,
        metadata,
        outgoing,
        events,
    } = call;
    let mut send_request = match send_request.ready().await {
        Ok(sr) => sr,
        Err(e) => {
            let _ = events.send(CallEvent::Failed(format!("h2 not ready: {e}")));
            return;
        }
    };
    let uri = match http::uri::Builder::new()
        .scheme("https")
        .authority(authority.as_str())
        .path_and_query(path.as_str())
        .build()
    {
        Ok(uri) => uri,
        Err(e) => {
            let _ = events.send(CallEvent::Failed(format!("bad grpc path: {e}")));
            return;
        }
    };
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .version(Version::HTTP_2)
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .header("user-agent", "littlelaw-rust/0.1")
        .body(())
        .expect("static request parts are valid");
    metadata_to_headers(&metadata, request.headers_mut());
    let (response, send_stream) = match send_request.send_request(request, false) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = events.send(CallEvent::Failed(format!("h2 send_request: {e}")));
            return;
        }
    };
    // 发送/接收拆成两个任务并发推进:双向流任一方向堵住不拖另一方向。
    futures::future::join(
        client_send_loop(send_stream, outgoing),
        client_recv_loop(response, events),
    )
    .await;
}

async fn client_send_loop(
    mut stream: h2::SendStream<Bytes>,
    mut outgoing: fmpsc::Receiver<OutMsg>,
) {
    let mut finished = false;
    while let Some(msg) = outgoing.next().await {
        match msg {
            OutMsg::Data(data) => {
                if finished {
                    continue;
                }
                let framed = frame_message(&data);
                if !send_data_with_capacity(&mut stream, framed).await {
                    return;
                }
            }
            OutMsg::Finish => {
                if !finished {
                    finished = true;
                    let _ = stream.send_data(Bytes::new(), true);
                }
            }
        }
    }
    if !finished {
        // Call 被 drop 且未半关:取消流。
        stream.send_reset(h2::Reason::CANCEL);
    }
}

/// 尊重 flow-control 容量发送一帧;返回 false 表示流已断。
async fn send_data_with_capacity(stream: &mut h2::SendStream<Bytes>, data: Bytes) -> bool {
    let len = data.len();
    while stream.capacity() < len {
        stream.reserve_capacity(len);
        match poll_fn(|cx| stream.poll_capacity(cx)).await {
            Some(Ok(_)) => {}
            _ => return false,
        }
    }
    stream.send_data(data, false).is_ok()
}

async fn client_recv_loop(
    response: h2::client::ResponseFuture,
    events: mpsc::SyncSender<CallEvent>,
) {
    let response = match response.await {
        Ok(r) => r,
        Err(e) => {
            let _ = events.send(CallEvent::Failed(format!("h2 response: {e}")));
            return;
        }
    };
    // trailers-only:状态直接在响应头里(服务端未发消息即结束)。
    if let Some(status) = status_from_headers(response.headers()) {
        let _ = events.send(CallEvent::End(status));
        return;
    }
    let mut body = response.into_body();
    let mut parser = FrameParser::new();
    loop {
        match body.data().await {
            Some(Ok(chunk)) => {
                let len = chunk.len();
                match parser.push(&chunk) {
                    Ok(messages) => {
                        for msg in messages {
                            if !send_event(&events, CallEvent::Message(msg)).await {
                                return; // 接收方已 drop Call
                            }
                        }
                    }
                    Err(e) => {
                        let _ = events.send(CallEvent::Failed(e.to_string()));
                        return;
                    }
                }
                // 消息入队后才释放窗口:慢消费者背压传回对端。
                let _ = body.flow_control().release_capacity(len);
            }
            Some(Err(e)) => {
                let _ = events.send(CallEvent::Failed(format!("h2 body: {e}")));
                return;
            }
            None => break,
        }
    }
    if let Err(e) = parser.finish() {
        let _ = events.send(CallEvent::Failed(e.to_string()));
        return;
    }
    match body.trailers().await {
        Ok(Some(trailers)) => {
            let status = status_from_headers(&trailers).unwrap_or_else(|| {
                GrpcStatus::new(code::UNKNOWN, "missing grpc-status in trailers")
            });
            let _ = events.send(CallEvent::End(status));
        }
        Ok(None) => {
            let _ = events.send(CallEvent::End(GrpcStatus::new(
                code::UNKNOWN,
                "missing grpc trailers",
            )));
        }
        Err(e) => {
            let _ = events.send(CallEvent::Failed(format!("h2 trailers: {e}")));
        }
    }
}

/// 向有界同步 channel 投递事件;满则让步等待(不堵 driver 线程
/// 的其他任务——本任务 Pending 时 executor 仍轮询其余 future)。
async fn send_event<T>(sender: &mpsc::SyncSender<T>, mut item: T) -> bool {
    loop {
        match sender.try_send(item) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Full(back)) => {
                item = back;
                poll_fn(|cx| {
                    cx.waker().wake_by_ref();
                    Poll::Pending::<()>
                })
                .await;
            }
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
        }
    }
}

// ------------------------------------------------------------------ 服务端

/// 服务端 call 回调:同步阻塞模型,每个 call 一个线程执行 handle。
/// handler 读 IncomingCall::recv 的请求消息流、send 响应消息,
/// 返回即以 OK 状态结束(或先 finish 指定状态)。鉴权(ll-token
/// 等)由 handler 按 metadata 自行判定,失败 finish(UNAUTHENTICATED)
/// 且不必读请求流——传输层会以 trailers-only 回应。
pub trait Handler: Send + Sync {
    fn handle(&self, call: IncomingCall);
}

impl<F> Handler for F
where
    F: Fn(IncomingCall) + Send + Sync,
{
    fn handle(&self, call: IncomingCall) {
        self(call)
    }
}

/// 服务端收到的一次 RPC。方法均为 &self,可 Arc 后分线程收发。
pub struct IncomingCall {
    pub path: String,
    pub metadata: Vec<(String, String)>,
    /// 传输层观测到的真实来源地址(配对限流键 / lastHost 用;
    /// 不要用 :authority,那是本机拨号目标)。对应 Dart
    /// `ServiceCall.remoteAddress`。
    pub peer_addr: Option<SocketAddr>,
    incoming: Mutex<mpsc::Receiver<Option<Vec<u8>>>>,
    outgoing: fmpsc::Sender<ServerOut>,
    finished: AtomicBool,
}

enum ServerOut {
    Data(Vec<u8>),
    Finish(GrpcStatus),
}

impl IncomingCall {
    /// 阻塞收下一条请求消息;None = 客户端半关或连接断开。
    pub fn recv(&self) -> Option<Vec<u8>> {
        let rx = self.incoming.lock().unwrap();
        match rx.recv() {
            Ok(item) => item,
            Err(_) => None,
        }
    }

    /// 带超时的 recv:外层 None = 超时,内层 None = 流结束。
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Option<Vec<u8>>> {
        let rx = self.incoming.lock().unwrap();
        match rx.recv_timeout(timeout) {
            Ok(item) => Some(item),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(None),
        }
    }

    /// 排队一条响应消息(阻塞至入队;call 已结束返回 Io 错误)。
    pub fn send(&self, msg: &[u8]) -> Result<()> {
        if msg.len() > MAX_MESSAGE_BYTES {
            return Err(Error::Arg("grpc message too large"));
        }
        if self.finished.load(Ordering::Relaxed) {
            return Err(Error::Io("call already finished".into()));
        }
        send_blocking(&self.outgoing, ServerOut::Data(msg.to_vec()))
    }

    /// 以指定状态结束 call(只生效一次);之后 send 返回错误。
    /// handler 直接返回等价于 finish(GrpcStatus::ok())。
    pub fn finish(&self, status: GrpcStatus) {
        if !self.finished.swap(true, Ordering::Relaxed) {
            let _ = send_blocking(&self.outgoing, ServerOut::Finish(status));
        }
    }
}

/// gRPC-over-TLS 服务端:TLS 监听 + 每连接一 driver 线程 +
/// 每 call 一 handler 线程。shutdown() 停监听并断开现有连接。
pub struct Server {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl Server {
    /// 绑定监听(addr 端口可为 0,实际端口见 local_addr)。
    /// cert/key 为本机 identity 的 PEM(与 Dart serveEngine 同源)。
    pub fn bind(
        addr: SocketAddr,
        cert_pem: &str,
        key_pem: &str,
        handler: Arc<dyn Handler>,
    ) -> Result<Server> {
        ignore_sigpipe_once();
        let config = server_config(cert_pem, key_pem)?;
        let listener =
            TcpListener::bind(addr).map_err(|e| Error::Io(format!("bind {addr}: {e}")))?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let accept_shutdown = shutdown.clone();
        let accept_thread = std::thread::Builder::new()
            .name("llcore-transport-accept".into())
            .spawn(move || {
                accept_loop(listener, config, handler, accept_shutdown);
            })
            .map_err(|e| Error::Io(format!("spawn accept thread: {e}")))?;
        Ok(Server {
            local_addr,
            shutdown,
            accept_thread: Some(accept_thread),
        })
    }

    /// 用本机 Identity 直接起服。
    pub fn bind_identity(
        addr: SocketAddr,
        identity: &Identity,
        handler: Arc<dyn Handler>,
    ) -> Result<Server> {
        Self::bind(addr, &identity.cert_pem, &identity.key_pem, handler)
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn accept_loop(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    handler: Arc<dyn Handler>,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((sock, peer)) => {
                let config = config.clone();
                let handler = handler.clone();
                let conn_shutdown = shutdown.clone();
                if let Err(e) = std::thread::Builder::new()
                    .name("llcore-transport-conn".into())
                    .spawn(move || {
                        serve_connection(sock, peer, config, handler, conn_shutdown);
                    })
                {
                    // 线程起不来时连接被直接丢弃,客户端只看到
                    // generic closed;留日志区分资源耗尽。
                    eprintln!("llcore transport: spawn connection thread for {peer} failed: {e}");
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn serve_connection(
    sock: TcpStream,
    peer_addr: SocketAddr,
    config: Arc<ServerConfig>,
    handler: Arc<dyn Handler>,
    shutdown: Arc<AtomicBool>,
) {
    // listener 是非阻塞的(accept 轮询 shutdown);Darwin 的
    // accept socket 继承 O_NONBLOCK,必须切回阻塞再握手,
    // 否则 complete_io 首读 WouldBlock 直接关连接(iOS/mac
    // 真机配对全灭的真因;Linux 不继承故本地测试未暴露)。
    sock.set_nonblocking(false).ok();
    sock.set_read_timeout(Some(Duration::from_secs(10))).ok();
    sock.set_write_timeout(Some(Duration::from_secs(10))).ok();
    let conn = match ServerConnection::new(config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("llcore transport: tls server connection for {peer_addr} failed: {e}");
            return;
        }
    };
    let io = match finish_handshake(conn, sock) {
        Ok(io) => io,
        Err(e) => {
            // 握手失败(扫描/非 TLS/ALPN 不符/证书问题)断开,
            // 但留日志:真机配对被关时这是第一排查点。
            eprintln!("llcore transport: tls handshake from {peer_addr} failed: {e}");
            return;
        }
    };
    let progress = io.progress.clone();
    drive(server_driver(io, peer_addr, handler, shutdown), &progress);
}

async fn server_driver(
    io: TlsIo<ServerConnection>,
    peer_addr: SocketAddr,
    handler: Arc<dyn Handler>,
    shutdown: Arc<AtomicBool>,
) {
    let mut builder = h2::server::Builder::new();
    tune_h2_server(&mut builder);
    let mut connection = match builder.handshake(io).await {
        Ok(c) => c,
        Err(e) => {
            // 此前静默关连接:客户端只看到 generic closed,
            // 服务端无任何线索。至少留一行可排查的日志。
            eprintln!("llcore transport: h2 server handshake from {peer_addr} failed: {e}");
            return;
        }
    };
    let mut keepalive = Keepalive::new(connection.ping_pong());
    let mut tasks = FuturesUnordered::new();
    let mut tick = Tick::default();
    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        keepalive.tick();
        futures::select_biased! {
            accepted = connection.accept().fuse() => {
                match accepted {
                    Some(Ok((request, respond))) => {
                        tasks.push(server_call(request, respond, peer_addr, handler.clone()));
                    }
                    Some(Err(e)) => {
                        eprintln!(
                            "llcore transport: h2 server connection from {peer_addr} error: {e}");
                        break;
                    }
                    None => break,
                }
            }
            _ = async {
                if tasks.is_empty() {
                    futures::future::pending::<()>().await;
                } else {
                    tasks.next().await;
                }
            }.fuse() => {}
            _ = (&mut tick).fuse() => {}
        }
    }
}

async fn server_call(
    request: Request<h2::RecvStream>,
    respond: h2::server::SendResponse<Bytes>,
    peer_addr: SocketAddr,
    handler: Arc<dyn Handler>,
) {
    let path = request.uri().path().to_string();
    let metadata = headers_to_metadata(request.headers());
    let body = request.into_body();

    let (in_tx, in_rx) = mpsc::sync_channel::<Option<Vec<u8>>>(64);
    let (out_tx, out_rx) = fmpsc::channel::<ServerOut>(64);
    let call = IncomingCall {
        path,
        metadata,
        peer_addr: Some(peer_addr),
        incoming: Mutex::new(in_rx),
        outgoing: out_tx,
        finished: AtomicBool::new(false),
    };
    // handler 同步阻塞跑在自己的线程;panic 转 INTERNAL,不拖垮连接
    // (release profile panic=abort 时与全仓约定一致,无法捕获)。
    let path_for_log = call.path.clone();
    let handler_thread = std::thread::Builder::new()
        .name("llcore-transport-handler".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                handler.handle(call);
            }));
            result.is_ok()
        });
    let handler_thread = match handler_thread {
        Ok(t) => t,
        Err(e) => {
            eprintln!(
                "llcore transport: spawn handler thread for {path_for_log} from {peer_addr} failed: {e}"
            );
            return;
        }
    };

    futures::future::join(
        server_recv_loop(body, in_tx),
        server_send_loop(respond, out_rx),
    )
    .await;
    // handler 线程若还堵在 recv/send 上,channel 已断会让它退出;
    // 不 join——它可能在做慢业务,连接 driver 不等它。
    drop(handler_thread);
}

/// 请求体 → handler 的入向 channel;客户端半关时投递 None。
async fn server_recv_loop(mut body: h2::RecvStream, in_tx: mpsc::SyncSender<Option<Vec<u8>>>) {
    let mut parser = FrameParser::new();
    loop {
        match body.data().await {
            Some(Ok(chunk)) => {
                let len = chunk.len();
                match parser.push(&chunk) {
                    Ok(messages) => {
                        for msg in messages {
                            if !send_event(&in_tx, Some(msg)).await {
                                return; // handler 已结束,不再消费请求流
                            }
                        }
                    }
                    Err(_) => break,
                }
                let _ = body.flow_control().release_capacity(len);
            }
            Some(Err(_)) | None => break,
        }
    }
    let _ = send_event(&in_tx, None).await;
}

/// handler 的出向 channel → 响应。首条消息前先发响应头;
/// 未发消息直接 Finish 走 trailers-only(鉴权拒绝等场景)。
async fn server_send_loop(
    mut respond: h2::server::SendResponse<Bytes>,
    mut out_rx: fmpsc::Receiver<ServerOut>,
) {
    let mut stream: Option<h2::SendStream<Bytes>> = None;
    while let Some(item) = out_rx.next().await {
        match item {
            ServerOut::Data(data) => {
                if stream.is_none() {
                    let response = Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/grpc")
                        .body(())
                        .expect("static response parts are valid");
                    match respond.send_response(response, false) {
                        Ok(s) => stream = Some(s),
                        Err(_) => return,
                    }
                }
                let framed = frame_message(&data);
                if !send_data_with_capacity(stream.as_mut().unwrap(), framed).await {
                    return;
                }
            }
            ServerOut::Finish(status) => {
                finish_response(&mut respond, stream.take(), &status);
                return;
            }
        }
    }
    // handler 返回且未显式 finish:OK 收尾。out_rx 关闭只发生在
    // IncomingCall 被 drop 之后,即 handler 已返回。
    finish_response(&mut respond, stream.take(), &GrpcStatus::ok());
}

fn finish_response(
    respond: &mut h2::server::SendResponse<Bytes>,
    stream: Option<h2::SendStream<Bytes>>,
    status: &GrpcStatus,
) {
    match stream {
        Some(mut stream) => {
            let _ = stream.send_trailers(status_trailers(status));
        }
        None => {
            // trailers-only:状态放响应头,end_of_stream 一次发完。
            let mut response = Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/grpc")
                .body(())
                .expect("static response parts are valid");
            *response.headers_mut() = {
                let mut headers = response.headers().clone();
                headers.extend(status_trailers(status));
                headers
            };
            let _ = respond.send_response(response, true);
        }
    }
}

// ------------------------------------------------------------ 尾注
//
// 已知取舍/遗留:
// - 轮询 executor:空闲连接 1ms 节拍醒一次(每连接一线程)。
//   桌面/局域网可接受;移动端常驻需换 mio reactor 或把节拍
//   放宽到心跳量级,届时只动 drive()/TlsIo 的唤醒方式,API 不变。
// - 不协商 gRPC 压缩(grpc-encoding):Dart 侧同样未启用 codec,
//   收到压缩帧按 Format 错误断流。
// - 二进制 metadata(-bin)按 base64 文本透传,不编解码;
//   ll-device-id/ll-token 均为 ASCII,不受影响。
// - 无客户端证书(mTLS):与 Dart 一致,调用方身份靠 ll-token。
