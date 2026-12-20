//! transfer 文件传输状态机(阶段 5):与 Dart
//! `core/lib/src/transfer/transfer.dart` 的逐项对齐,
//! 线协议零变更。gRPC 直连数据面(FetchFile 1MiB 分帧)属传输层,
//! 不在此层;本模块只处理信封帧 FileFetchRequest/FileData/FileDataAck
//! (proto.rs),与 sync 引擎的 FileFetchRequested/FileDataReceived/
//! FileDataAcked/FileCancelled 事件对接。
//!
//! 形态为 sans-IO(与 sync 一致):不持有 socket/stream/定时器。
//! 门面把 sync 事件转交本模块,拿回 [`TransferOutcome`]:待发信封
//! (复用 [`crate::sync::Outgoing`],mailbox_safe 恒 false——文件帧
//! 不走离线邮箱,与 Dart 一致)与事件(进度/终态/store 文件状态变更)。
//! 时间由调用方以 now_ms 注入,停滞判定与重试靠 [`TransferManager::tick`]
//! 驱动(门面建议 1s 一 tick)。投递失败由门面经
//! [`TransferManager::note_undelivered`] 回报(Dart sendEnvelope 返回
//! false 的等价物)。
//!
//! 唯一例外:.part 落盘与完成重命名走 std fs(路径由调用方给),源/汇
//! 以 trait 抽象([`FileSource`]/[`ReceiveSink`]),内存实现供测试与
//! 平台壳自备存储。落盘加密复用 crypto::FileVault(.llenc)。
//!
//! 与 Dart 对齐的语义:
//! - 拉取式:接收方发 FileFetchRequest(offset=.part 已收字节),天然
//! 断点续传;attempt 会话号重试自增,旧 attempt 帧丢弃(attempt=0
//! 为旧端兼容放行);
//! - 发送侧 48KiB 分帧(给信封开销留余量,整帧 < DataChannel 64KiB
//! 上限),ACK 窗口背压:在途未确认 >= 1MiB 时停发等 ACK,30s 无
//! ACK 进展中止供源;源缺失/帧未投递立即中止(接收方停滞重试后
//! 明确失败,线行为与 Dart 一致,本地另发 ServeAborted 事件定位);
//! - 同一 (peer,file) 新 fetch 取代旧供源;不同 peer 并发拉同一文件
//! 互不干扰(群多源);来源 peer 校验,非当前会话 peer 的帧丢弃;
//! - 接收侧单帧上限 128KiB、累计不超过声明大小,超限终态失败且帧
//! 不落盘;声明大小异常(负数/.part 超长)清除.part 并失败;
//! - 重复帧跳过;收满声明大小即收尾(不等 last);last 提前但未收满
//! 为截断失败,保留.part;整包 SHA-256 校验(llcrypto),不符删除
//!.part 失败;无声明 hash 时跳过校验(旧端兼容);
//! - 停滞自愈:30s 无数据 / 拉取请求未投递 → 2s 后以新 attempt 从
//! 已收偏移重发,最多重试 3 次,耗尽终态失败(.part 保留可再拉);
//! - 取消:接收取消保留.part、文件状态回 pending;对端 FileCancel
//! 只停该 peer 供源,若本端正从该 peer 拉取则同时取消接收;
//! - 完成落盘:最终名在落盘瞬间去重领取("name (i).ext",含.llenc
//! 变体查重),有 vault 时加密为.llenc 并删明文.part。
//!
//! 相对 Dart 的有意偏差(均为本地行为,不改线协议):
//! - 乱序帧在窗口内缓冲、部分重叠帧裁剪前缀后拼接(Dart 判偏移
//! 错乱走停滞重试);缓冲上限 = ACK 窗口,超限丢帧等重试补齐;
//! - 重试计数在收到新的连续数据后清零(Dart 全程累计不重置);
//! - 本地取消接收时主动发 FileCancel 信封给对端(Dart 仅置本地
//! 标记,由 UI 另调 sync.sendFileCancel;重复取消幂等无害);
//! - 发送侧等最终 ACK 确认才报 Done,ACK 丢失 30s 后 ServeAborted
//! (Dart 发完即返回);ACK 偏移钳制到已发偏移(Dart 不钳);
//! - 进度带速度(bytes_per_sec,EWMA;Dart 无此字段),发送进度以
//! 已确认(acked)字节计(Dart 供源不发进度事件);
//! - rename 跨设备失败时回退 copy+remove(Dart 直接抛错失败);
//! - 状态机为 &mut self 单线程(sync 为 &self+Mutex;门面如需跨
//! 线程共享自行加锁),不持有 store:文件状态经事件回报门面落库,
//! 已完成消息不重复拉取、启动恢复扫描、群多源逐源尝试、收件
//! 目录/文件名净化、vault 解密缓存供源、解绑删最终文件等策略
//! 均属门面(对应 Dart TransferManager 的 store/UI 耦合部分)。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::crypto::FileVault;
use crate::proto::{Envelope, FileCancel, FileData, FileDataAck, FileFetchRequest, Payload};
use crate::store::Message;
use crate::sync::Outgoing;
use crate::util::hex_encode;

/// 信封式数据面单帧数据量(Dart envelopeChunkSize)。
pub const ENVELOPE_CHUNK_SIZE: usize = 48 * 1024;
/// 发送侧 ACK 窗口:在途未确认字节上限(Dart _ackWindowBytes)。
pub const ACK_WINDOW_BYTES: u64 = 1024 * 1024;
/// 接收侧单帧上限,防恶意/畸形对端巨帧(Dart _maxEnvelopeFrameBytes)。
pub const MAX_ENVELOPE_FRAME_BYTES: usize = 128 * 1024;
/// 无数据停滞判定(Dart envelopeStallTimeout)。
pub const STALL_TIMEOUT_MS: i64 = 30_000;
/// 停滞/未投递自动重试次数上限(Dart envelopeMaxRetries)。
pub const MAX_RETRIES: u32 = 3;
/// 重试间隔(Dart envelopeRetryDelay)。
pub const RETRY_DELAY_MS: i64 = 2_000;
/// 发送侧等 ACK 超时(Dart 供源背压等待 30s)。
pub const ACK_TIMEOUT_MS: i64 = 30_000;
/// vault 密文后缀(Dart FileVault.encExt)。
pub const VAULT_ENC_EXT: &str = ".llenc";

/// 可调参数;缺省与 Dart TransferManager 一致。测试可缩小帧/窗口/超时。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferConfig {
pub chunk_size: usize,
pub ack_window_bytes: u64,
pub max_frame_bytes: usize,
pub stall_timeout_ms: i64,
pub max_retries: u32,
pub retry_delay_ms: i64,
pub ack_timeout_ms: i64,
}

impl Default for TransferConfig {
fn default() -> Self {
TransferConfig {
chunk_size: ENVELOPE_CHUNK_SIZE,
ack_window_bytes: ACK_WINDOW_BYTES,
max_frame_bytes: MAX_ENVELOPE_FRAME_BYTES,
stall_timeout_ms: STALL_TIMEOUT_MS,
max_retries: MAX_RETRIES,
retry_delay_ms: RETRY_DELAY_MS,
ack_timeout_ms: ACK_TIMEOUT_MS,
}
}
}

impl TransferConfig {
fn sanitized(mut self) -> Self {
self.chunk_size = self.chunk_size.max(1);
self.ack_window_bytes = self.ack_window_bytes.max(1);
self.max_frame_bytes = self.max_frame_bytes.max(self.chunk_size);
self.stall_timeout_ms = self.stall_timeout_ms.max(1);
self.retry_delay_ms = self.retry_delay_ms.max(0);
self.ack_timeout_ms = self.ack_timeout_ms.max(1);
self
}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
Send,
Receive,
}

impl Direction {
/// 与 Dart TransferProgress.direction* 字符串一致。
pub fn as_str(&self) -> &'static str {
match self {
Direction::Send => "send",
Direction::Receive => "receive",
}
}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressState {
Running,
Done,
Failed,
Cancelled,
}

impl ProgressState {
/// 与 Dart TransferProgress.state* 字符串一致。
pub fn as_str(&self) -> &'static str {
match self {
ProgressState::Running => "running",
ProgressState::Done => "done",
ProgressState::Failed => "failed",
ProgressState::Cancelled => "cancelled",
}
}
}

/// 终态/中止错误原因。Display 文案尽量与 Dart 错误串一致(UI 直显)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferFailReason {
/// 供源文件不在本机(未注册源)。
SourceMissing,
/// 源文件读取失败/被并发截断。
SourceUnreadable(String),
/// 拉取请求或数据帧未投递(无活链路,文件帧不走离线邮箱)。
Undelivered,
/// 发送侧等 ACK 超时中止供源。
AckTimeout,
/// 接收侧停滞重试耗尽。
Stall { retries: u32, detail: String},
/// 整包 SHA-256 不符(.part 已删除)。
Sha256Mismatch,
/// 收到字节数与声明不符(截断,.part 保留)。
SizeMismatch { received: u64, declared: u64},
/// 声明大小异常:负数或.part 超过声明(.part 已清除)。
DeclaredSizeInvalid { declared: i64, offset: u64},
/// 单帧超过接收上限。
FrameTooLarge { frame_bytes: usize, max: usize},
/// 累计接收将超过声明大小。
ExceedsDeclared { received: u64, frame_bytes: usize, declared: u64},
/// 本地 IO 失败(落盘/重命名/加密)。
Io(String),
Cancelled,
/// 已随解绑清除。
Purged,
}

impl std::fmt::Display for TransferFailReason {
fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
match self {
TransferFailReason::SourceMissing => write!(f, "源文件不在本机"),
TransferFailReason::SourceUnreadable(e) => write!(f, "源文件读取失败: {e}"),
TransferFailReason::Undelivered => {
write!(f, "拉取请求未投递(无活链路,文件帧不走离线邮箱)")
}
TransferFailReason::AckTimeout => write!(f, "等待对端 ACK 超时,供源中止"),
TransferFailReason::Stall { retries, detail} => write!(
f,
"中继传输失败:{detail};已自动重试 {retries} 次仍未恢复\
(断点保留可重试);请确认对方在线、app 在前台且本地网络权限已开"
),
TransferFailReason::Sha256Mismatch => write!(f, "sha256 mismatch"),
TransferFailReason::SizeMismatch { received, declared} => {
write!(f, "接收字节数与声明不符: {received}!= {declared}")
}
TransferFailReason::DeclaredSizeInvalid { declared, offset} => write!(
f,
"声明文件大小异常(size={declared}, offset={offset}),已清除.part"
),
TransferFailReason::FrameTooLarge { frame_bytes, max} => {
write!(f, "单帧超限: {frame_bytes} > {max}")
}
TransferFailReason::ExceedsDeclared {
received,
frame_bytes,
declared,
} => write!(
f,
"接收字节超过声明大小: {received} + {frame_bytes} > {declared}"
),
TransferFailReason::Io(e) => write!(f, "io error: {e}"),
TransferFailReason::Cancelled => write!(f, "已取消"),
TransferFailReason::Purged => write!(f, "已随解绑清除"),
}
}
}

/// 传输进度(UI 进度条),字段对应 Dart TransferProgress,另加速度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgress {
pub file_id: String,
pub msg_id: String,
pub peer_id: String,
pub file_name: String,
/// 声明总大小;未知(旧端未声明)为 0,与 Dart 一致。
pub total_bytes: u64,
/// 已收(接收)或已确认(发送)字节;失败时为当前已收,不回跳 0。
pub done_bytes: u64,
pub direction: Direction,
pub state: ProgressState,
pub error: Option<String>,
/// 数据路径,恒 "envelope"(gRPC 直连不在此层)。
pub via: &'static str,
/// EWMA 速度(字节/秒),终态为 0。
pub bytes_per_sec: u64,
}

/// 引擎事件:进度与终态给 UI,FileStateChanged 给门面落 store。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
Progress(TransferProgress),
/// 门面据此调 store.update_file_state(msg_id, state, file_path)。
/// state 取 Message::FILE_STATE_*;Done 时 file_path 为实际存放
/// 路径(有 vault 时为.llenc 路径),其余为 None。
FileStateChanged {
msg_id: String,
state: i64,
file_path: Option<String>,
},
/// 接收完成并已落盘(Progress Done 之后发)。
ReceiveFinished {
file_id: String,
msg_id: String,
peer_id: String,
stored_path: PathBuf,
total_bytes: u64,
},
/// 接收终态失败(Progress Failed 之后发),reason 供程序化处理。
ReceiveFailed {
file_id: String,
msg_id: String,
peer_id: String,
reason: TransferFailReason,
received: u64,
},
/// 停滞重试已排期(tick 到期后发新 attempt 拉取请求)。
Retrying {
file_id: String,
peer_id: String,
retry: u32,
max_retries: u32,
reason: String,
},
/// 供源开始(收到 fetch 且源可用)。
ServeStarted {
peer_id: String,
file_id: String,
offset: u64,
total_bytes: u64,
},
/// 供源完成(最终 ACK 已确认,或零字节/已收齐的空 last 帧已发)。
ServeFinished {
peer_id: String,
file_id: String,
total_bytes: u64,
},
/// 供源中止:源缺失/未投递/ACK 超时/取消。线行为与 Dart 一致
/// (不回错误帧,接收方停滞重试后明确失败),此事件仅供本地定位。
ServeAborted {
peer_id: String,
file_id: String,
reason: TransferFailReason,
},
}

/// 一次调用的全部产出:待发信封 + 事件。
#[derive(Debug, Default)]
pub struct TransferOutcome {
pub outgoing: Vec<Outgoing>,
pub events: Vec<TransferEvent>,
}

impl TransferOutcome {
fn new() -> Self {
TransferOutcome::default()
}
fn extend(&mut self, other: TransferOutcome) {
self.outgoing.extend(other.outgoing);
self.events.extend(other.events);
}
}

// ------------------------------------------------------------ 源 / 汇

/// 发送侧文件源。须为明文:vault 密文由门面先解密到缓存再注册
/// (Dart _plaintextFor 的等价步骤,属门面策略)。
pub trait FileSource: Send + Sync {
fn len(&self) -> io::Result<u64>;
/// 从 offset 读至多 buf.len() 字节,返回实际字节数(可短读;
/// offset>=len 返回 0)。
fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
}

/// 内存源(测试/小文件)。
pub struct MemorySource {
data: Arc<[u8]>,
}

impl MemorySource {
pub fn new(data: impl Into<Arc<[u8]>>) -> Self {
MemorySource { data: data.into()}
}
}

impl FileSource for MemorySource {
fn len(&self) -> io::Result<u64> {
Ok(self.data.len() as u64)
}
fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
let start = (offset as usize).min(self.data.len());
let n = buf.len().min(self.data.len() - start);
buf[..n].copy_from_slice(&self.data[start..start + n]);
Ok(n)
}
}

/// 磁盘文件源。每次 read_at 重新打开,源被删/截断能及时暴露
/// (与 Dart 供源时查 exists + 流式读的可见性一致)。
pub struct PathSource {
path: PathBuf,
}

impl PathSource {
pub fn new(path: impl Into<PathBuf>) -> Self {
PathSource { path: path.into()}
}
pub fn path(&self) -> &Path {
&self.path
}
}

impl FileSource for PathSource {
fn len(&self) -> io::Result<u64> {
Ok(fs::metadata(&self.path)?.len())
}
fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
let mut file = File::open(&self.path)?;
file.seek(SeekFrom::Start(offset))?;
let mut filled = 0;
while filled < buf.len() {
match file.read(&mut buf[filled..]) {
Ok(0) => break,
Ok(n) => filled += n,
Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
Err(e) => return Err(e),
}
}
Ok(filled)
}
}

/// 接收侧汇:.part 追加写 + 整包校验 + 完成落盘。
pub trait ReceiveSink: Send {
/// 当前已落盘字节(断点续传 offset)。
fn len(&self) -> u64;
fn append(&mut self, data: &[u8]) -> io::Result<()>;
/// 已落盘内容的 SHA-256 hex(小写,与消息 file_sha256 同格式)。
fn sha256_hex(&mut self) -> io::Result<String>;
/// 删除.part(校验失败/声明异常/解绑清除时)。
fn discard(&mut self) -> io::Result<()>;
/// 完成落盘:在 final_path 基础上领取不冲突的最终名,有 vault
/// 时加密为 "<最终名>.llenc" 并删除.part,返回实际存放路径。
fn finish(
&mut self,
final_path: &Path,
vault: Option<&FileVault>,
now_ms: i64,
) -> io::Result<PathBuf>;
}

/// 在 base 基础上领取不存在的最终路径(Dart _claimFinalPath):
/// "name.ext" → "name (1).ext" → …;vault 时连.llenc 变体一起查重。
fn claim_final_path(base: &Path, vault: bool, now_ms: i64) -> PathBuf {
let taken = |p: &Path| {
p.exists() || (vault && PathBuf::from(format!("{}{VAULT_ENC_EXT}", p.display())).exists())
};
if!taken(base) {
return base.to_path_buf();
}
let parent = base.parent().map(|p| p.to_path_buf()).unwrap_or_default();
let file_name = base
.file_name()
.map(|n| n.to_string_lossy().into_owned())
.unwrap_or_else(|| "file".to_string());
let (stem, ext) = match file_name.rfind('.') {
Some(dot) if dot > 0 => (file_name[..dot].to_string(), file_name[dot..].to_string()),
_ => (file_name, String::new()),
};
for i in 1..999 {
let candidate = parent.join(format!("{stem} ({i}){ext}"));
if!taken(&candidate) {
return candidate;
}
}
parent.join(format!("{stem}-{now_ms}{ext}"))
}

///.part 文件汇(std fs)。part_path/final_path 均由调用方给
/// (目录规划与文件名净化属门面,对应 Dart _folderFor/_sanitize)。
pub struct PartFileSink {
part_path: PathBuf,
file: Option<File>,
len: u64,
}

impl PartFileSink {
/// 打开(不存在则创建).part 追加写;父目录自动创建。
pub fn open(part_path: impl Into<PathBuf>) -> io::Result<Self> {
let part_path = part_path.into();
if let Some(parent) = part_path.parent() {
if!parent.as_os_str().is_empty() {
fs::create_dir_all(parent)?;
}
}
let file = OpenOptions::new()
.create(true)
.append(true)
.open(&part_path)?;
let len = file.metadata()?.len();
Ok(PartFileSink {
part_path,
file: Some(file),
len,
})
}

pub fn part_path(&self) -> &Path {
&self.part_path
}

fn close(&mut self) {
if let Some(file) = self.file.take() {
let _ = file.sync_data();
drop(file);
}
}
}

impl ReceiveSink for PartFileSink {
fn len(&self) -> u64 {
self.len
}

fn append(&mut self, data: &[u8]) -> io::Result<()> {
let file = self
.file
.as_mut()
.ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "part file closed"))?;
file.write_all(data)?;
self.len += data.len() as u64;
Ok(())
}

fn sha256_hex(&mut self) -> io::Result<String> {
if let Some(file) = self.file.as_mut() {
file.sync_data()?;
}
// llcrypto 流式文件哈希(64KiB 分块,不整文件入内存)。
// Rust 安全 API 只有整块 sha256,故走其 C ABI 入口;路径非
// UTF-8 时回退整读 + 整块哈希。
if let Some(path) = self.part_path.to_str() {
if let Ok(c_path) = std::ffi::CString::new(path) {
let mut out = [0u8; 32];
// SAFETY: c_path 为 NUL 结尾有效字符串,out 可写 32B。
let rc = unsafe { llcrypto::ll_sha256_file(c_path.as_ptr(), out.as_mut_ptr())};
if rc == llcrypto::LL_OK {
return Ok(hex_encode(&out));
}
return Err(io::Error::new(
io::ErrorKind::Other,
format!("ll_sha256_file failed: {rc}"),
));
}
}
let data = fs::read(&self.part_path)?;
Ok(hex_encode(&llcrypto::sha256(&data)))
}

fn discard(&mut self) -> io::Result<()> {
self.close();
match fs::remove_file(&self.part_path) {
Ok(()) => Ok(()),
Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
Err(e) => Err(e),
}
}

fn finish(
&mut self,
final_path: &Path,
vault: Option<&FileVault>,
now_ms: i64,
) -> io::Result<PathBuf> {
self.close();
if let Some(parent) = final_path.parent() {
if!parent.as_os_str().is_empty() {
fs::create_dir_all(parent)?;
}
}
let claimed = claim_final_path(final_path, vault.is_some(), now_ms);
match vault {
Some(vault) => {
let stored = PathBuf::from(format!("{}{VAULT_ENC_EXT}", claimed.display()));
vault
.encrypt_file(&self.part_path, &stored)
.map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
let _ = fs::remove_file(&self.part_path);
Ok(stored)
}
None => {
if fs::rename(&self.part_path, &claimed).is_err() {
// 跨设备 rename 失败回退 copy+remove。
fs::copy(&self.part_path, &claimed)?;
fs::remove_file(&self.part_path)?;
}
Ok(claimed)
}
}
}
}

/// 内存汇状态(测试可持句柄在完成后查内容)。
#[derive(Debug, Default)]
pub struct MemorySinkState {
pub data: Vec<u8>,
pub finished_path: Option<PathBuf>,
pub discarded: bool,
}

/// 内存汇(测试)。finish 不写盘,仅记录目标路径。
pub struct MemorySink {
state: Arc<Mutex<MemorySinkState>>,
}

impl MemorySink {
pub fn new() -> Self {
MemorySink {
state: Arc::new(Mutex::new(MemorySinkState::default())),
}
}
pub fn with_data(data: Vec<u8>) -> Self {
MemorySink {
state: Arc::new(Mutex::new(MemorySinkState {
data,
..Default::default()
})),
}
}
pub fn handle(&self) -> Arc<Mutex<MemorySinkState>> {
Arc::clone(&self.state)
}
}

impl Default for MemorySink {
fn default() -> Self {
Self::new()
}
}

impl ReceiveSink for MemorySink {
fn len(&self) -> u64 {
self.state.lock().unwrap().data.len() as u64
}
fn append(&mut self, data: &[u8]) -> io::Result<()> {
self.state.lock().unwrap().data.extend_from_slice(data);
Ok(())
}
fn sha256_hex(&mut self) -> io::Result<String> {
let state = self.state.lock().unwrap();
Ok(hex_encode(&llcrypto::sha256(&state.data)))
}
fn discard(&mut self) -> io::Result<()> {
let mut state = self.state.lock().unwrap();
state.data.clear();
state.discarded = true;
Ok(())
}
fn finish(
&mut self,
final_path: &Path,
_vault: Option<&FileVault>,
_now_ms: i64,
) -> io::Result<PathBuf> {
self.state.lock().unwrap().finished_path = Some(final_path.to_path_buf());
Ok(final_path.to_path_buf())
}
}

// ------------------------------------------------------------ 会话

/// EWMA 速度计:以 done 字节的推进速率估算,终态归零由调用方处理。
#[derive(Debug, Clone, Copy)]
struct SpeedMeter {
    last_ms: i64,
    last_bytes: u64,
    bps: f64,
}

impl SpeedMeter {
    fn new(now_ms: i64, bytes: u64) -> Self {
        SpeedMeter {
            last_ms: now_ms,
            last_bytes: bytes,
            bps: 0.0,
        }
    }
    fn update(&mut self, now_ms: i64, bytes: u64) -> u64 {
        let dt = now_ms - self.last_ms;
        if dt > 0 && bytes >= self.last_bytes {
            let inst = (bytes - self.last_bytes) as f64 * 1000.0 / dt as f64;
            self.bps = if self.bps == 0.0 {
                inst
            } else {
                self.bps * 0.7 + inst * 0.3
            };
            self.last_ms = now_ms;
            self.last_bytes = bytes;
        }
        self.bps as u64
    }
}

struct ServeSession {
    peer_id: String,
    file_id: String,
    attempt: u32,
    total: u64,
    sent_offset: u64,
    acked_offset: u64,
    sent_last: bool,
    last_ack_ms: i64,
    speed: SpeedMeter,
}

struct BufferedFrame {
    data: Vec<u8>,
    last: bool,
}

struct ReceiveSession {
    peer_id: String,
    msg_id: String,
    file_id: String,
    file_name: String,
    declared: Option<u64>,
    expected_sha256: Option<String>,
    final_path: PathBuf,
    sink: Box<dyn ReceiveSink>,
    received: u64,
    attempt: u32,
    retries: u32,
    last_data_ms: i64,
    retry_at_ms: Option<i64>,
    /// 乱序缓冲:offset → 帧;总量受 ACK 窗口封顶。
    buffered: BTreeMap<u64, BufferedFrame>,
    buffered_bytes: u64,
    speed: SpeedMeter,
}

impl ReceiveSession {
    fn progress(&self, state: ProgressState, error: Option<String>, bps: u64) -> TransferProgress {
        TransferProgress {
            file_id: self.file_id.clone(),
            msg_id: self.msg_id.clone(),
            peer_id: self.peer_id.clone(),
            file_name: self.file_name.clone(),
            total_bytes: self.declared.unwrap_or(0),
            done_bytes: self.received,
            direction: Direction::Receive,
            state,
            error,
            via: "envelope",
            bytes_per_sec: bps,
        }
    }
}

/// 开始接收的参数。file_size/file_sha256 来自文件消息声明
/// (None/空 = 旧端未声明);final_path 为期望最终路径(落盘瞬间
/// 去重领取,实际路径见 ReceiveFinished.stored_path)。
pub struct ReceiveRequest {
    pub peer_id: String,
    pub msg_id: String,
    pub file_id: String,
    pub file_name: String,
    pub file_size: Option<i64>,
    pub file_sha256: Option<String>,
    pub final_path: PathBuf,
    pub sink: Box<dyn ReceiveSink>,
}

impl ReceiveRequest {
    /// 从 store 消息构造(peer_id 为当前拉取来源,群多源时逐源传入)。
    /// 消息无 file_id 时返回 None。
    pub fn from_message(
        msg: &Message,
        peer_id: impl Into<String>,
        final_path: PathBuf,
        sink: Box<dyn ReceiveSink>,
    ) -> Option<Self> {
        let file_id = msg.file_id.clone()?;
        Some(ReceiveRequest {
            peer_id: peer_id.into(),
            msg_id: msg.msg_id.clone(),
            file_name: msg.file_name.clone().unwrap_or_else(|| file_id.clone()),
            file_id,
            file_size: msg.file_size,
            file_sha256: msg.file_sha256.clone(),
            final_path,
            sink,
        })
    }
}

/// 文件传输状态机。单线程 &mut self;门面负责:把 sync 事件转入、
/// 把 outgoing 交传输层投递并回报未投递、按事件落 store 文件状态、
/// 周期 tick、启动恢复/群多源/自动接受等策略。
pub struct TransferManager {
    config: TransferConfig,
    vault: Option<Arc<FileVault>>,
    sources: HashMap<String, Arc<dyn FileSource>>,
    serves: HashMap<(String, String), ServeSession>,
    receives: HashMap<String, ReceiveSession>,
    attempts: HashMap<String, u32>,
    purged: HashSet<String>,
    envelope_counter: u64,
}

impl Default for TransferManager {
    fn default() -> Self {
        Self::new(TransferConfig::default())
    }
}

impl TransferManager {
    pub fn new(config: TransferConfig) -> Self {
        TransferManager {
            config: config.sanitized(),
            vault: None,
            sources: HashMap::new(),
            serves: HashMap::new(),
            receives: HashMap::new(),
            attempts: HashMap::new(),
            purged: HashSet::new(),
            envelope_counter: 0,
        }
    }

    /// 设置落盘加密(非空时收到的文件以 .llenc 存放,Dart vault)。
    pub fn set_vault(&mut self, vault: Option<Arc<FileVault>>) {
        self.vault = vault;
    }

    pub fn config(&self) -> TransferConfig {
        self.config
    }

    pub fn is_receiving(&self, file_id: &str) -> bool {
        self.receives.contains_key(file_id)
    }

    pub fn is_serving(&self, peer_id: &str, file_id: &str) -> bool {
        self.serves
            .contains_key(&(peer_id.to_string(), file_id.to_string()))
    }

    /// 当前接收已落盘字节(无会话为 None)。
    pub fn received_bytes(&self, file_id: &str) -> Option<u64> {
        self.receives.get(file_id).map(|s| s.received)
    }

    // -------------------------------------------------------- 源注册

    /// 注册发送源(本端发出的文件 / 已下载完成可为群成员供源的文件)。
    /// 重启后源表丢失时,门面按 store 消息 file_path 重新注册
    /// (Dart _findSentFile 的等价步骤)。
    pub fn register_source(&mut self, file_id: impl Into<String>, source: Arc<dyn FileSource>) {
        self.sources.insert(file_id.into(), source);
    }

    pub fn unregister_source(&mut self, file_id: &str) {
        self.sources.remove(file_id);
    }

    pub fn has_source(&self, file_id: &str) -> bool {
        self.sources.contains_key(file_id)
    }

    // -------------------------------------------------------- 信封工具

    fn envelope_id(&mut self) -> String {
        let mut b = [0u8; 16];
        if llcrypto::random_bytes(&mut b) {
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            let h = hex_encode(&b);
            format!(
                "{}-{}-{}-{}-{}",
                &h[0..8],
                &h[8..12],
                &h[12..16],
                &h[16..20],
                &h[20..32]
            )
        } else {
            // 随机源失败兜底:信封 id 只需唯一,不承载安全语义。
            self.envelope_counter += 1;
            format!("ll-transfer-{}", self.envelope_counter)
        }
    }

    fn outgoing(&mut self, peer_id: &str, payload: Payload) -> Outgoing {
        Outgoing {
            peer_id: peer_id.to_string(),
            envelope: Envelope {
                id: self.envelope_id(),
                payload: Some(payload),
                present: 0,
                unknown: Vec::new(),
            },
            // 文件帧不走离线邮箱(Dart sendEnvelope + sync mailbox_safe)。
            mailbox_safe: false,
        }
    }

    fn next_attempt(&mut self, file_id: &str) -> u32 {
        let next = self.attempts.get(file_id).copied().unwrap_or(0).wrapping_add(1);
        // 0 是旧端兼容哨兵,本端 attempt 永不为 0。
        let next = if next == 0 { 1 } else { next };
        self.attempts.insert(file_id.to_string(), next);
        next
    }

    // -------------------------------------------------------- 接收侧

    /// 开始/恢复拉取(可重复调用:同 file 正在接收时去重无-op;
    /// 已完成消息不重复拉取由门面按 store 状态判断)。
    /// 产出 FileFetchRequest(offset=sink 已有字节)+ transferring
    /// 状态事件;声明大小异常时清除 .part 并终态失败。
    pub fn start_receive(&mut self, now_ms: i64, req: ReceiveRequest) -> TransferOutcome {
        let mut out = TransferOutcome::new();
        if self.purged.contains(&req.file_id) || self.receives.contains_key(&req.file_id) {
            return out;
        }
        let offset = req.sink.len();
        // 声明大小前置校验(Dart _checkDeclaredSize)。
        if let Some(declared) = req.file_size {
            if declared < 0 || offset > declared as u64 {
                let mut sink = req.sink;
                let _ = sink.discard();
                let reason = TransferFailReason::DeclaredSizeInvalid { declared, offset };
                out.events.push(TransferEvent::Progress(TransferProgress {
                    file_id: req.file_id.clone(),
                    msg_id: req.msg_id.clone(),
                    peer_id: req.peer_id.clone(),
                    file_name: req.file_name.clone(),
                    total_bytes: declared.max(0) as u64,
                    done_bytes: offset,
                    direction: Direction::Receive,
                    state: ProgressState::Failed,
                    error: Some(reason.to_string()),
                    via: "envelope",
                    bytes_per_sec: 0,
                }));
                out.events.push(TransferEvent::FileStateChanged {
                    msg_id: req.msg_id.clone(),
                    state: Message::FILE_STATE_FAILED,
                    file_path: None,
                });
                out.events.push(TransferEvent::ReceiveFailed {
                    file_id: req.file_id,
                    msg_id: req.msg_id,
                    peer_id: req.peer_id,
                    reason,
                    received: offset,
                });
                return out;
            }
        }
        let attempt = self.next_attempt(&req.file_id);
        let session = ReceiveSession {
            peer_id: req.peer_id,
            msg_id: req.msg_id,
            file_id: req.file_id,
            file_name: req.file_name,
            declared: req.file_size.map(|s| s as u64),
            expected_sha256: req.file_sha256.filter(|s| !s.is_empty()),
            final_path: req.final_path,
            sink: req.sink,
            received: offset,
            attempt,
            retries: 0,
            last_data_ms: now_ms,
            retry_at_ms: None,
            buffered: BTreeMap::new(),
            buffered_bytes: 0,
            speed: SpeedMeter::new(now_ms, offset),
        };
        out.events.push(TransferEvent::FileStateChanged {
            msg_id: session.msg_id.clone(),
            state: Message::FILE_STATE_TRANSFERRING,
            file_path: None,
        });
        out.events.push(TransferEvent::Progress(
            session.progress(ProgressState::Running, None, 0),
        ));
        let fetch = self.outgoing(
            &session.peer_id.clone(),
            Payload::FileFetch(FileFetchRequest {
                file_id: session.file_id.clone(),
                offset: clamp_i64(offset),
                attempt,
                present: 0,
                unknown: Vec::new(),
            }),
        );
        out.outgoing.push(fetch);
        self.receives.insert(session.file_id.clone(), session);
        out
    }

    /// 处理入站 FileData 帧(sync FileDataReceived 转交)。
    /// 来源 peer/attempt 不符、重复帧直接丢弃;乱序帧窗口内缓冲;
    /// 超限终态失败;收齐后校验并落盘。
    pub fn handle_file_data(
        &mut self,
        now_ms: i64,
        peer_id: &str,
        frame: FileData,
    ) -> TransferOutcome {
        let mut out = TransferOutcome::new();
        let Some(mut session) = self.receives.remove(&frame.file_id) else {
            return out;
        };
        // 来源校验:只接受当前拉取会话 peer 的帧(防群内其他成员或
        // 迟到旧源注入错位数据污染 .part)。
        if session.peer_id != peer_id {
            self.receives.insert(session.file_id.clone(), session);
            return out;
        }
        // 旧 attempt 迟到帧丢弃;attempt=0 为旧端兼容放行。
        if frame.attempt != 0 && frame.attempt != session.attempt {
            self.receives.insert(session.file_id.clone(), session);
            return out;
        }
        if frame.offset < 0 {
            // 畸形帧丢弃,靠停滞重试自愈。
            self.receives.insert(session.file_id.clone(), session);
            return out;
        }
        let frame_offset = frame.offset as u64;
        let frame_end = frame_offset.saturating_add(frame.data.len() as u64);

        // 入站帧校验(Dart _checkIncomingFrame):超限终态失败,帧不落盘。
        if frame.data.len() > self.config.max_frame_bytes {
            let reason = TransferFailReason::FrameTooLarge {
                frame_bytes: frame.data.len(),
                max: self.config.max_frame_bytes,
            };
            self.fail_receive(&mut out, session, reason, false);
            return out;
        }
        if let Some(declared) = session.declared {
            if frame_end > declared {
                let reason = TransferFailReason::ExceedsDeclared {
                    received: session.received,
                    frame_bytes: frame.data.len(),
                    declared,
                };
                self.fail_receive(&mut out, session, reason, false);
                return out;
            }
        }

        let before = session.received;
        let mut finished = false;
        if frame_end <= session.received {
            // 重复帧跳过;带 last 说明发送侧已到文件尾(零字节/已齐
            // 续传/提前结束),收尾判定交 finish_receive(截断校验)。
            if frame.last {
                finished = true;
            }
        } else if frame_offset <= session.received {
            // 连续帧(或部分重叠:裁剪已收前缀)。
            let skip = (session.received - frame_offset) as usize;
            match self.append_frame(&mut session, &frame.data[skip..], frame.last) {
                Ok(done) => finished = done,
                Err(reason) => {
                    self.fail_receive(&mut out, session, reason, false);
                    return out;
                }
            }
        } else {
            // 乱序帧:窗口内缓冲,等空洞补齐后排空;超限丢帧等重试。
            let already = session
                .buffered
                .get(&frame_offset)
                .map(|f| f.data.len())
                .unwrap_or(0);
            if session.buffered_bytes - already as u64 + frame.data.len() as u64
                <= self.config.ack_window_bytes
            {
                session.buffered_bytes =
                    session.buffered_bytes - already as u64 + frame.data.len() as u64;
                session.buffered.insert(
                    frame_offset,
                    BufferedFrame {
                        data: frame.data,
                        last: frame.last,
                    },
                );
            }
        }

        if !finished {
            match self.drain_buffered(&mut session) {
                Ok(done) => finished = done,
                Err(reason) => {
                    self.fail_receive(&mut out, session, reason, false);
                    return out;
                }
            }
        }

        if session.received > before {
            session.last_data_ms = now_ms;
            session.retry_at_ms = None;
            session.retries = 0; // 有进展即清零(偏差见模块头)
            let bps = session.speed.update(now_ms, session.received);
            // 数据帧回执(窗口背压):回报已落盘连续偏移。ACK 未投递
            // 不立即失败——发送侧停滞后本端停滞重试会重新拉取。
            let ack = self.outgoing(
                &session.peer_id.clone(),
                Payload::FileDataAck(FileDataAck {
                    file_id: session.file_id.clone(),
                    acked_offset: clamp_i64(session.received),
                    attempt: session.attempt,
                    present: 0,
                    unknown: Vec::new(),
                }),
            );
            out.outgoing.push(ack);
            if !finished {
                out.events.push(TransferEvent::Progress(
                    session.progress(ProgressState::Running, None, bps),
                ));
            }
        }

        if finished {
            self.finish_receive(&mut out, now_ms, session);
        } else {
            self.receives.insert(session.file_id.clone(), session);
        }
        out
    }

    /// 追加连续数据;返回是否收齐(last 或达声明大小)。
    fn append_frame(
        &self,
        session: &mut ReceiveSession,
        data: &[u8],
        last: bool,
    ) -> Result<bool, TransferFailReason> {
        if !data.is_empty() {
            session
                .sink
                .append(data)
                .map_err(|e| TransferFailReason::Io(e.to_string()))?;
            session.received += data.len() as u64;
        }
        Ok(last || session.declared == Some(session.received))
    }

    /// 排空乱序缓冲中已连续的部分(含部分重叠裁剪)。
    fn drain_buffered(
        &self,
        session: &mut ReceiveSession,
    ) -> Result<bool, TransferFailReason> {
        loop {
            let Some((&offset, _)) = session.buffered.iter().next() else {
                return Ok(false);
            };
            let frame = session.buffered.get(&offset).unwrap();
            let end = offset + frame.data.len() as u64;
            if end <= session.received {
                // 已被连续帧覆盖的缓冲帧:若带 last 且已收满则收尾。
                let last = frame.last;
                let frame = session.buffered.remove(&offset).unwrap();
                session.buffered_bytes -= frame.data.len() as u64;
                if last {
                    return Ok(true);
                }
                continue;
            }
            if offset > session.received {
                return Ok(false); // 空洞未补齐
            }
            let frame = session.buffered.remove(&offset).unwrap();
            session.buffered_bytes -= frame.data.len() as u64;
            let skip = (session.received - offset) as usize;
            if self.append_frame(session, &frame.data[skip..], frame.last)? {
                return Ok(true);
            }
        }
    }

    /// 收齐后收尾:截断校验 → SHA-256 校验 → 落盘重命名/加密。
    fn finish_receive(
        &mut self,
        out: &mut TransferOutcome,
        now_ms: i64,
        mut session: ReceiveSession,
    ) {
        if let Some(declared) = session.declared {
            if session.received != declared {
                let reason = TransferFailReason::SizeMismatch {
                    received: session.received,
                    declared,
                };
                self.fail_receive(out, session, reason, false);
                return;
            }
        }
        if let Some(expected) = session.expected_sha256.clone() {
            match session.sink.sha256_hex() {
                Ok(digest) if digest.eq_ignore_ascii_case(&expected) => {}
                Ok(_) => {
                    // 校验失败不留坏文件(Dart 删 .part)。
                    self.fail_receive(out, session, TransferFailReason::Sha256Mismatch, true);
                    return;
                }
                Err(e) => {
                    let reason = TransferFailReason::Io(e.to_string());
                    self.fail_receive(out, session, reason, false);
                    return;
                }
            }
        }
        if self.purged.contains(&session.file_id) {
            let _ = session.sink.discard();
            return;
        }
        let vault = self.vault.clone();
        match session
            .sink
            .finish(&session.final_path.clone(), vault.as_deref(), now_ms)
        {
            Ok(stored_path) => {
                self.attempts.remove(&session.file_id);
                out.events.push(TransferEvent::FileStateChanged {
                    msg_id: session.msg_id.clone(),
                    state: Message::FILE_STATE_DONE,
                    file_path: Some(stored_path.to_string_lossy().into_owned()),
                });
                out.events.push(TransferEvent::Progress(
                    session.progress(ProgressState::Done, None, 0),
                ));
                out.events.push(TransferEvent::ReceiveFinished {
                    file_id: session.file_id.clone(),
                    msg_id: session.msg_id.clone(),
                    peer_id: session.peer_id.clone(),
                    stored_path,
                    total_bytes: session.declared.unwrap_or(session.received),
                });
            }
            Err(e) => {
                let reason = TransferFailReason::Io(e.to_string());
                self.fail_receive(out, session, reason, false);
            }
        }
    }

    /// 接收终态失败:状态 failed + 进度/原因事件;.part 按 discard 决定去留。
    fn fail_receive(
        &mut self,
        out: &mut TransferOutcome,
        mut session: ReceiveSession,
        reason: TransferFailReason,
        discard_part: bool,
    ) {
        if discard_part {
            let _ = session.sink.discard();
        }
        out.events.push(TransferEvent::FileStateChanged {
            msg_id: session.msg_id.clone(),
            state: Message::FILE_STATE_FAILED,
            file_path: None,
        });
        out.events.push(TransferEvent::Progress(session.progress(
            ProgressState::Failed,
            Some(reason.to_string()),
            0,
        )));
        out.events.push(TransferEvent::ReceiveFailed {
            file_id: session.file_id.clone(),
            msg_id: session.msg_id.clone(),
            peer_id: session.peer_id.clone(),
            reason,
            received: session.received,
        });
    }

    /// 停滞处理:排期重试或耗尽失败。detail 为停滞原因文案。
    fn stall_receive(
        &mut self,
        out: &mut TransferOutcome,
        now_ms: i64,
        mut session: ReceiveSession,
        detail: String,
    ) {
        if session.retries >= self.config.max_retries {
            let received = session.received;
            let declared = session
                .declared
                .map(|d| d.to_string())
                .unwrap_or_else(|| "?".to_string());
            let reason = TransferFailReason::Stall {
                retries: session.retries,
                detail: format!("{detail}(已收 {received}/{declared} 字节)"),
            };
            self.fail_receive(out, session, reason, false);
            return;
        }
        session.retries += 1;
        session.retry_at_ms = Some(now_ms + self.config.retry_delay_ms);
        out.events.push(TransferEvent::Retrying {
            file_id: session.file_id.clone(),
            peer_id: session.peer_id.clone(),
            retry: session.retries,
            max_retries: self.config.max_retries,
            reason: detail,
        });
        self.receives.insert(session.file_id.clone(), session);
    }

    // -------------------------------------------------------- 发送侧

    /// 处理对端拉取请求(sync FileFetchRequested 转交)。
    /// 同 (peer,file) 旧供源被取代;源缺失只发本地中止事件不回帧
    /// (接收方停滞重试后明确失败,与 Dart 线行为一致)。
    pub fn handle_fetch_request(
        &mut self,
        now_ms: i64,
        peer_id: &str,
        req: FileFetchRequest,
    ) -> TransferOutcome {
        let mut out = TransferOutcome::new();
        let key = (peer_id.to_string(), req.file_id.clone());
        // 新请求取代旧供源(旧循环的迟到帧靠 attempt 过滤)。
        self.serves.remove(&key);
        let Some(source) = self.sources.get(&req.file_id).cloned() else {
            out.events.push(TransferEvent::ServeAborted {
                peer_id: peer_id.to_string(),
                file_id: req.file_id,
                reason: TransferFailReason::SourceMissing,
            });
            return out;
        };
        let total = match source.len() {
            Ok(total) => total,
            Err(e) => {
                out.events.push(TransferEvent::ServeAborted {
                    peer_id: peer_id.to_string(),
                    file_id: req.file_id,
                    reason: if e.kind() == io::ErrorKind::NotFound {
                        TransferFailReason::SourceMissing
                    } else {
                        TransferFailReason::SourceUnreadable(e.to_string())
                    },
                });
                return out;
            }
        };
        // 负 offset 是畸形请求,钳到 0(接收方帧偏移校验会自行拒绝错位帧)。
        let start = req.offset.max(0) as u64;
        out.events.push(TransferEvent::ServeStarted {
            peer_id: peer_id.to_string(),
            file_id: req.file_id.clone(),
            offset: start,
            total_bytes: total,
        });
        if start >= total {
            // 零字节文件 / 接收方已齐:补发空 last 帧收尾,不等 ACK。
            let frame = self.outgoing(
                peer_id,
                Payload::FileData(FileData {
                    file_id: req.file_id.clone(),
                    offset: clamp_i64(start),
                    data: Vec::new(),
                    last: true,
                    attempt: req.attempt,
                    present: 0,
                    unknown: Vec::new(),
                }),
            );
            out.outgoing.push(frame);
            out.events.push(TransferEvent::ServeFinished {
                peer_id: peer_id.to_string(),
                file_id: req.file_id,
                total_bytes: total,
            });
            return out;
        }
        let mut session = ServeSession {
            peer_id: peer_id.to_string(),
            file_id: req.file_id,
            attempt: req.attempt,
            total,
            sent_offset: start,
            acked_offset: start,
            sent_last: false,
            last_ack_ms: now_ms,
            speed: SpeedMeter::new(now_ms, start),
        };
        self.pump_serve(&mut out, &source, &mut session);
        if !session.sent_last || session.acked_offset < session.total {
            // pump 中止时 sent_last 仍 false 但会话已无意义:以
            // ServeAborted 事件区分——pump 失败时把 total 置 0 标记。
            if session.total > 0 {
                self.serves.insert(key, session);
            }
        }
        out
    }

    /// 按 ACK 窗口分帧发送,直到窗口满或发完。读源失败中止供源
    /// (不发假 last 帧诱使接收方删 .part),以 total=0 标记会话作废。
    fn pump_serve(
        &mut self,
        out: &mut TransferOutcome,
        source: &Arc<dyn FileSource>,
        session: &mut ServeSession,
    ) {
        while session.sent_offset < session.total {
            let in_flight = session.sent_offset - session.acked_offset;
            // 背压:在途未确认达到窗口上限时停发等 ACK(Dart 同口径,
            // 在途可达窗口 + 一帧);至少发一帧防窗口配置过小死锁。
            if in_flight >= self.config.ack_window_bytes && in_flight > 0 {
                return;
            }
            let want = ((session.total - session.sent_offset) as usize)
                .min(self.config.chunk_size);
            let mut buf = vec![0u8; want];
            match source.read_at(session.sent_offset, &mut buf) {
                Ok(0) => {
                    // 短读到空(文件被并发截断):中止,接收方超时后
                    // 可断点重试,不发假 last。
                    out.events.push(TransferEvent::ServeAborted {
                        peer_id: session.peer_id.clone(),
                        file_id: session.file_id.clone(),
                        reason: TransferFailReason::SourceUnreadable(
                            "source truncated during serve".to_string(),
                        ),
                    });
                    session.total = 0;
                    return;
                }
                Ok(n) => {
                    buf.truncate(n);
                    let end = session.sent_offset + n as u64;
                    let last = end >= session.total;
                    let frame = self.outgoing(
                        &session.peer_id.clone(),
                        Payload::FileData(FileData {
                            file_id: session.file_id.clone(),
                            offset: clamp_i64(session.sent_offset),
                            data: buf,
                            last,
                            attempt: session.attempt,
                            present: 0,
                            unknown: Vec::new(),
                        }),
                    );
                    out.outgoing.push(frame);
                    session.sent_offset = end;
                    session.sent_last = last;
                }
                Err(e) => {
                    out.events.push(TransferEvent::ServeAborted {
                        peer_id: session.peer_id.clone(),
                        file_id: session.file_id.clone(),
                        reason: if e.kind() == io::ErrorKind::NotFound {
                            TransferFailReason::SourceMissing
                        } else {
                            TransferFailReason::SourceUnreadable(e.to_string())
                        },
                    });
                    session.total = 0;
                    return;
                }
            }
        }
    }

    /// 处理对端 ACK(sync FileDataAcked 转交):推进窗口继续分帧。
    /// ACK 单调递增吸收迟到/重复 ACK,不看 attempt(Dart 事件不带
    /// attempt,同 peer 重试的迟到 ACK 靠单调性吸收)。
    pub fn handle_file_data_ack(
        &mut self,
        now_ms: i64,
        peer_id: &str,
        ack: FileDataAck,
    ) -> TransferOutcome {
        let mut out = TransferOutcome::new();
        let key = (peer_id.to_string(), ack.file_id.clone());
        let Some(mut session) = self.serves.remove(&key) else {
            return out;
        };
        let acked = (ack.acked_offset.max(0) as u64).min(session.sent_offset);
        if acked > session.acked_offset {
            session.acked_offset = acked;
            session.last_ack_ms = now_ms;
            let bps = session.speed.update(now_ms, acked);
            out.events.push(TransferEvent::Progress(TransferProgress {
                file_id: session.file_id.clone(),
                msg_id: String::new(),
                peer_id: session.peer_id.clone(),
                file_name: String::new(),
                total_bytes: session.total,
                done_bytes: acked,
                direction: Direction::Send,
                state: if acked >= session.total {
                    ProgressState::Done
                } else {
                    ProgressState::Running
                },
                error: None,
                via: "envelope",
                bytes_per_sec: if acked >= session.total { 0 } else { bps },
            }));
        }
        if session.sent_last && session.acked_offset >= session.total {
            out.events.push(TransferEvent::ServeFinished {
                peer_id: session.peer_id.clone(),
                file_id: session.file_id.clone(),
                total_bytes: session.total,
            });
            return out;
        }
        if let Some(source) = self.sources.get(&session.file_id).cloned() {
            self.pump_serve(&mut out, &source, &mut session);
        } else {
            out.events.push(TransferEvent::ServeAborted {
                peer_id: session.peer_id.clone(),
                file_id: session.file_id.clone(),
                reason: TransferFailReason::SourceMissing,
            });
            return out;
        }
        if session.total > 0 {
            self.serves.insert(key, session);
        }
        out
    }

    // -------------------------------------------------------- 取消 / 清除

    /// 本地取消接收:保留 .part 可断点再拉,文件状态回 pending,
    /// 并发 FileCancel 通知对端停供源;同时停本端对该文件的一切
    /// 供源(Dart cancelReceive 的 _cancelled 同样停供源循环)。
    pub fn cancel_receive(&mut self, file_id: &str) -> TransferOutcome {
        let mut out = TransferOutcome::new();
        if let Some(session) = self.receives.remove(file_id) {
            out.events.push(TransferEvent::FileStateChanged {
                msg_id: session.msg_id.clone(),
                state: Message::FILE_STATE_PENDING,
                file_path: None,
            });
            out.events.push(TransferEvent::Progress(
                session.progress(ProgressState::Cancelled, None, 0),
            ));
            let cancel = self.outgoing(
                &session.peer_id.clone(),
                Payload::FileCancel(FileCancel {
                    file_id: file_id.to_string(),
                    reason: String::new(),
                    present: 0,
                    unknown: Vec::new(),
                }),
            );
            out.outgoing.push(cancel);
        }
        self.stop_serves(&mut out, file_id, None, TransferFailReason::Cancelled);
        out
    }

    /// 对端取消(sync FileCancelled 转交):只停该 peer 的供源
    /// (群里一人取消不杀其他成员);若本端正从该 peer 拉取同一
    /// 文件,同时取消本端接收(状态回 pending,.part 保留)。
    pub fn handle_file_cancel(&mut self, peer_id: &str, file_id: &str) -> TransferOutcome {
        let mut out = TransferOutcome::new();
        self.stop_serves(
            &mut out,
            file_id,
            Some(peer_id),
            TransferFailReason::Cancelled,
        );
        let receiving_from_peer = self
            .receives
            .get(file_id)
            .map(|s| s.peer_id == peer_id)
            .unwrap_or(false);
        if receiving_from_peer {
            if let Some(session) = self.receives.remove(file_id) {
                out.events.push(TransferEvent::FileStateChanged {
                    msg_id: session.msg_id.clone(),
                    state: Message::FILE_STATE_PENDING,
                    file_path: None,
                });
                out.events.push(TransferEvent::Progress(
                    session.progress(ProgressState::Cancelled, None, 0),
                ));
            }
        }
        out
    }

    fn stop_serves(
        &mut self,
        out: &mut TransferOutcome,
        file_id: &str,
        only_peer: Option<&str>,
        reason: TransferFailReason,
    ) {
        let keys: Vec<(String, String)> = self
            .serves
            .keys()
            .filter(|(peer, file)| {
                file == file_id && only_peer.map(|p| p == peer).unwrap_or(true)
            })
            .cloned()
            .collect();
        for key in keys {
            self.serves.remove(&key);
            out.events.push(TransferEvent::ServeAborted {
                peer_id: key.0,
                file_id: key.1,
                reason: reason.clone(),
            });
        }
    }

    /// 解绑清除:标记 purged(不可逆,与 Dart _purgedFileIds 一致),
    /// 取消接收并删除 .part、停一切供源、注销源。最终文件删除与
    /// store 清理属门面(Dart purgeLocalMessageFiles 的路径策略部分)。
    pub fn purge_file(&mut self, file_id: &str) -> TransferOutcome {
        let mut out = TransferOutcome::new();
        self.purged.insert(file_id.to_string());
        if let Some(mut session) = self.receives.remove(file_id) {
            let _ = session.sink.discard();
            out.events.push(TransferEvent::Progress(
                session.progress(ProgressState::Cancelled, None, 0),
            ));
        }
        self.stop_serves(&mut out, file_id, None, TransferFailReason::Purged);
        self.sources.remove(file_id);
        out
    }

    // -------------------------------------------------------- 投递回报 / tick

    /// 传输层回报某信封未投递(无活链路)。拉取请求未投递走停滞
    /// 重试;数据帧未投递立即中止供源(继续发只会灌进虚空等 ACK
    /// 超时);ACK/FileCancel 未投递忽略(靠对端停滞重试自愈)。
    pub fn note_undelivered(
        &mut self,
        now_ms: i64,
        peer_id: &str,
        payload: &Payload,
    ) -> TransferOutcome {
        let mut out = TransferOutcome::new();
        match payload {
            Payload::FileFetch(req) => {
                if let Some(session) = self.receives.remove(&req.file_id) {
                    // 只认当前 attempt 的未投递回报,旧请求迟到回报忽略。
                    if session.attempt == req.attempt && session.peer_id == peer_id {
                        let detail = TransferFailReason::Undelivered.to_string();
                        self.stall_receive(&mut out, now_ms, session, detail);
                    } else {
                        self.receives.insert(session.file_id.clone(), session);
                    }
                }
            }
            Payload::FileData(frame) => {
                let key = (peer_id.to_string(), frame.file_id.clone());
                // 只认当前供源会话 attempt 的回报,旧会话迟到回报忽略。
                let current = self
                    .serves
                    .get(&key)
                    .map(|s| s.attempt == frame.attempt)
                    .unwrap_or(false);
                if current && self.serves.remove(&key).is_some() {
                    out.events.push(TransferEvent::ServeAborted {
                        peer_id: peer_id.to_string(),
                        file_id: frame.file_id.clone(),
                        reason: TransferFailReason::Undelivered,
                    });
                }
            }
            _ => {}
        }
        out
    }

    /// 时间推进:接收停滞判定/重试到期重发、供源 ACK 超时中止。
    /// 门面周期调用(建议 1s);now_ms 单调即可,不要求墙钟。
    pub fn tick(&mut self, now_ms: i64) -> TransferOutcome {
        let mut out = TransferOutcome::new();

        // 供源 ACK 超时:有在途未确认且超时无 ACK 进展即中止
        // (接收方 .part 保留,会断点重发拉取请求)。
        let serve_keys: Vec<(String, String)> = self.serves.keys().cloned().collect();
        for key in serve_keys {
            let timed_out = self
                .serves
                .get(&key)
                .map(|s| {
                    s.sent_offset > s.acked_offset
                        && now_ms - s.last_ack_ms >= self.config.ack_timeout_ms
                })
                .unwrap_or(false);
            if timed_out {
                self.serves.remove(&key);
                out.events.push(TransferEvent::ServeAborted {
                    peer_id: key.0,
                    file_id: key.1,
                    reason: TransferFailReason::AckTimeout,
                });
            }
        }

        // 接收:重试到期重发拉取请求;无数据超停滞阈值排期重试/失败。
        let receive_keys: Vec<String> = self.receives.keys().cloned().collect();
        for file_id in receive_keys {
            let Some(mut session) = self.receives.remove(&file_id) else {
                continue;
            };
            if let Some(retry_at) = session.retry_at_ms {
                if now_ms >= retry_at {
                    session.retry_at_ms = None;
                    session.buffered.clear();
                    session.buffered_bytes = 0;
                    session.attempt = self.next_attempt(&file_id);
                    session.last_data_ms = now_ms;
                    let fetch = self.outgoing(
                        &session.peer_id.clone(),
                        Payload::FileFetch(FileFetchRequest {
                            file_id: file_id.clone(),
                            offset: clamp_i64(session.received),
                            attempt: session.attempt,
                            present: 0,
                            unknown: Vec::new(),
                        }),
                    );
                    out.outgoing.push(fetch);
                }
                self.receives.insert(file_id, session);
                continue;
            }
            if now_ms - session.last_data_ms >= self.config.stall_timeout_ms {
                let detail = format!(
                    "{}无数据(链路停滞或对端未供源)",
                    if self.config.stall_timeout_ms >= 1000 {
                        format!("{}秒", self.config.stall_timeout_ms / 1000)
                    } else {
                        format!("{}毫秒", self.config.stall_timeout_ms)
                    }
                );
                self.stall_receive(&mut out, now_ms, session, detail);
            } else {
                self.receives.insert(file_id, session);
            }
        }
        out
    }
}

fn clamp_i64(v: u64) -> i64 {
    v.min(i64::MAX as u64) as i64
}

// ------------------------------------------------------------ 测试

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn make_data(n: usize) -> Vec<u8> {
        (0..n).map(|i| ((i * 31 + 7) % 251) as u8).collect()
    }

    fn sha_hex(data: &[u8]) -> String {
        hex_encode(&llcrypto::sha256(data))
    }

    fn receive_req(
        file_id: &str,
        data: &[u8],
        sink: Box<dyn ReceiveSink>,
    ) -> ReceiveRequest {
        ReceiveRequest {
            peer_id: "alice".to_string(),
            msg_id: "msg-1".to_string(),
            file_id: file_id.to_string(),
            file_name: "f.bin".to_string(),
            file_size: Some(data.len() as i64),
            file_sha256: Some(sha_hex(data)),
            final_path: PathBuf::from("/tmp/ll-transfer-test/f.bin"),
            sink,
        }
    }

    /// 双端回环:alice 供源、bob 接收,outgoing 按目标互转。
    struct Loop {
        sender: TransferManager,
        receiver: TransferManager,
        events: Vec<TransferEvent>,
        now: i64,
    }

    impl Loop {
        fn new(config: TransferConfig) -> Self {
            Loop {
                sender: TransferManager::new(config),
                receiver: TransferManager::new(config),
                events: Vec::new(),
                now: 0,
            }
        }

        fn route(&mut self, out: TransferOutcome) {
            let mut queue: VecDeque<(String, Payload)> = VecDeque::new();
            self.events.extend(out.events);
            for o in out.outgoing {
                queue.push_back((o.peer_id, o.envelope.payload.unwrap()));
            }
            while let Some((dest, payload)) = queue.pop_front() {
                self.now += 10;
                let out = if dest == "alice" {
                    match payload {
                        Payload::FileFetch(req) => {
                            self.sender.handle_fetch_request(self.now, "bob", req)
                        }
                        Payload::FileDataAck(ack) => {
                            self.sender.handle_file_data_ack(self.now, "bob", ack)
                        }
                        Payload::FileCancel(c) => {
                            self.sender.handle_file_cancel("bob", &c.file_id)
                        }
                        other => panic!("unexpected payload to sender: {other:?}"),
                    }
                } else {
                    match payload {
                        Payload::FileData(frame) => {
                            self.receiver.handle_file_data(self.now, "alice", frame)
                        }
                        other => panic!("unexpected payload to receiver: {other:?}"),
                    }
                };
                self.events.extend(out.events);
                for o in out.outgoing {
                    assert!(!o.mailbox_safe, "file frames must not use mailbox");
                    queue.push_back((o.peer_id, o.envelope.payload.unwrap()));
                }
            }
        }

        fn has_finished(&self) -> bool {
            self.events
                .iter()
                .any(|e| matches!(e, TransferEvent::ReceiveFinished { .. }))
        }
    }

    #[test]
    fn memory_full_flow() {
        let data = make_data(200_000);
        let mut lp = Loop::new(TransferConfig::default());
        lp.sender
            .register_source("file-1", Arc::new(MemorySource::new(data.clone())));
        let sink = MemorySink::new();
        let handle = sink.handle();
        let out = lp
            .receiver
            .start_receive(0, receive_req("file-1", &data, Box::new(sink)));
        // 首个产出:transferring 状态 + 拉取请求 offset=0 attempt=1。
        assert!(matches!(
            out.events[0],
            TransferEvent::FileStateChanged {
                state: Message::FILE_STATE_TRANSFERRING,
                ..
            }
        ));
        match &out.outgoing[0].envelope.payload {
            Some(Payload::FileFetch(req)) => {
                assert_eq!((req.offset, req.attempt), (0, 1));
            }
            other => panic!("expected fetch, got {other:?}"),
        }
        lp.route(out);
        assert!(lp.has_finished());
        assert_eq!(handle.lock().unwrap().data, data);
        assert!(!lp.receiver.is_receiving("file-1"));
        assert!(!lp.sender.is_serving("bob", "file-1"));
        // 完成事件序:done 状态(带路径) → Progress Done → ReceiveFinished
        // (其后还有 ACK 回到发送侧的 ServeFinished)。
        let pos = lp
            .events
            .iter()
            .position(|e| matches!(e, TransferEvent::ReceiveFinished { .. }))
            .unwrap();
        assert!(matches!(
            &lp.events[pos - 2],
            TransferEvent::FileStateChanged {
                state: Message::FILE_STATE_DONE,
                file_path: Some(_),
                ..
            }
        ));
        assert!(matches!(
            &lp.events[pos - 1],
            TransferEvent::Progress(p)
                if p.state == ProgressState::Done && p.done_bytes == 200_000
        ));
        // 速度有采样(接收或发送进度)。
        assert!(lp.events.iter().any(|e| matches!(
            e,
            TransferEvent::Progress(p) if p.bytes_per_sec > 0
        )));
    }

    #[test]
    fn resume_from_offset() {
        let data = make_data(200_000);
        let mut lp = Loop::new(TransferConfig::default());
        lp.sender
            .register_source("file-1", Arc::new(MemorySource::new(data.clone())));
        let sink = MemorySink::with_data(data[..100_000].to_vec());
        let handle = sink.handle();
        let out = lp
            .receiver
            .start_receive(0, receive_req("file-1", &data, Box::new(sink)));
        match &out.outgoing[0].envelope.payload {
            Some(Payload::FileFetch(req)) => assert_eq!(req.offset, 100_000),
            other => panic!("expected fetch, got {other:?}"),
        }
        lp.route(out);
        assert!(lp.has_finished());
        assert_eq!(handle.lock().unwrap().data, data);
    }

    #[test]
    fn zero_byte_file() {
        let data: Vec<u8> = Vec::new();
        let mut lp = Loop::new(TransferConfig::default());
        lp.sender
            .register_source("file-0", Arc::new(MemorySource::new(data.clone())));
        let sink = MemorySink::new();
        let handle = sink.handle();
        let out = lp
            .receiver
            .start_receive(0, receive_req("file-0", &data, Box::new(sink)));
        lp.route(out);
        assert!(lp.has_finished());
        assert!(handle.lock().unwrap().data.is_empty());
    }

    #[test]
    fn ack_window_backpressure() {
        let data = make_data(3 * 1024 * 1024);
        let mut sender = TransferManager::default();
        sender.register_source("big", Arc::new(MemorySource::new(data)));
        let out = sender.handle_fetch_request(
            0,
            "bob",
            FileFetchRequest {
                file_id: "big".to_string(),
                offset: 0,
                attempt: 1,
                present: 0,
                unknown: Vec::new(),
            },
        );
        // 窗口 1MiB / 帧 48KiB:在途 < 窗口时发帧,共 22 帧后停发。
        assert_eq!(out.outgoing.len(), 22);
        let mut sent: u64 = 0;
        for o in &out.outgoing {
            match &o.envelope.payload {
                Some(Payload::FileData(frame)) => {
                    assert!(frame.data.len() <= ENVELOPE_CHUNK_SIZE);
                    assert_eq!(frame.offset as u64, sent);
                    assert!(!frame.last);
                    sent += frame.data.len() as u64;
                }
                other => panic!("expected data frame, got {other:?}"),
            }
        }
        assert!(sent >= ACK_WINDOW_BYTES && sent < ACK_WINDOW_BYTES + ENVELOPE_CHUNK_SIZE as u64);
        // ACK 一帧只放行一帧。
        let out = sender.handle_file_data_ack(
            10,
            "bob",
            FileDataAck {
                file_id: "big".to_string(),
                acked_offset: ENVELOPE_CHUNK_SIZE as i64,
                attempt: 1,
                present: 0,
                unknown: Vec::new(),
            },
        );
        assert_eq!(out.outgoing.len(), 1);
        sent += ENVELOPE_CHUNK_SIZE as u64;
        // 逐段 ACK 已发偏移直至完成,每段在途不超窗口+一帧。
        let mut now = 20;
        loop {
            let out = sender.handle_file_data_ack(
                now,
                "bob",
                FileDataAck {
                    file_id: "big".to_string(),
                    acked_offset: sent as i64,
                    attempt: 1,
                    present: 0,
                    unknown: Vec::new(),
                },
            );
            now += 10;
            if out
                .events
                .iter()
                .any(|e| matches!(e, TransferEvent::ServeFinished { .. }))
            {
                break;
            }
            assert!(!out.outgoing.is_empty(), "window must reopen after ack");
            let mut batch = 0u64;
            for o in &out.outgoing {
                if let Some(Payload::FileData(frame)) = &o.envelope.payload {
                    batch += frame.data.len() as u64;
                }
            }
            assert!(batch < ACK_WINDOW_BYTES + ENVELOPE_CHUNK_SIZE as u64);
            sent += batch;
        }
        assert_eq!(sent, 3 * 1024 * 1024);
        assert!(!sender.is_serving("bob", "big"));
    }

    #[test]
    fn stall_retry_then_fail() {
        let data = make_data(1000);
        let mut receiver = TransferManager::default();
        let out = receiver.start_receive(
            0,
            receive_req("file-1", &data, Box::new(MemorySink::new())),
        );
        assert_eq!(out.outgoing.len(), 1);
        // 30s 内无事发生。
        assert!(receiver.tick(29_999).events.is_empty());
        // 第 1 次停滞:排期重试,2s 后发新 attempt。
        let out = receiver.tick(30_000);
        assert!(matches!(
            out.events[0],
            TransferEvent::Retrying { retry: 1, .. }
        ));
        assert!(receiver.tick(31_999).outgoing.is_empty());
        let out = receiver.tick(32_000);
        match &out.outgoing[0].envelope.payload {
            Some(Payload::FileFetch(req)) => assert_eq!((req.offset, req.attempt), (0, 2)),
            other => panic!("expected fetch, got {other:?}"),
        }
        // 再停滞 2 次重试(attempt 3、4),第 4 次停滞耗尽失败。
        let mut now = 32_000;
        for attempt in [3, 4] {
            now += 30_000;
            let out = receiver.tick(now);
            assert!(matches!(out.events[0], TransferEvent::Retrying { .. }));
            now += 2_000;
            let out = receiver.tick(now);
            match &out.outgoing[0].envelope.payload {
                Some(Payload::FileFetch(req)) => assert_eq!(req.attempt, attempt),
                other => panic!("expected fetch, got {other:?}"),
            }
        }
        let out = receiver.tick(now + 30_000);
        assert!(out.events.iter().any(|e| matches!(
            e,
            TransferEvent::ReceiveFailed {
                reason: TransferFailReason::Stall { retries: 3, .. },
                ..
            }
        )));
        assert!(out.events.iter().any(|e| matches!(
            e,
            TransferEvent::FileStateChanged {
                state: Message::FILE_STATE_FAILED,
                ..
            }
        )));
        assert!(!receiver.is_receiving("file-1"));
    }

    #[test]
    fn undelivered_fetch_retries() {
        let data = make_data(1000);
        let mut receiver = TransferManager::default();
        let out = receiver.start_receive(
            0,
            receive_req("file-1", &data, Box::new(MemorySink::new())),
        );
        let payload = out.outgoing[0].envelope.payload.clone().unwrap();
        let out = receiver.note_undelivered(100, "alice", &payload);
        assert!(matches!(
            out.events[0],
            TransferEvent::Retrying { retry: 1, .. }
        ));
        let out = receiver.tick(2_100);
        match &out.outgoing[0].envelope.payload {
            Some(Payload::FileFetch(req)) => assert_eq!(req.attempt, 2),
            other => panic!("expected fetch, got {other:?}"),
        }
    }

    #[test]
    fn out_of_order_duplicate_overlap_frames() {
        let data = make_data(300);
        let mut receiver = TransferManager::default();
        let sink = MemorySink::new();
        let handle = sink.handle();
        receiver.start_receive(0, receive_req("file-1", &data, Box::new(sink)));
        let frame = |offset: usize, len: usize, last: bool, attempt: u32| FileData {
            file_id: "file-1".to_string(),
            offset: offset as i64,
            data: data[offset..offset + len].to_vec(),
            last,
            attempt,
            present: 0,
            unknown: Vec::new(),
        };
        // 错 peer / 旧 attempt 帧丢弃。
        let out = receiver.handle_file_data(10, "mallory", frame(0, 100, false, 1));
        assert!(out.outgoing.is_empty() && out.events.is_empty());
        let out = receiver.handle_file_data(10, "alice", frame(0, 100, false, 99));
        assert!(out.outgoing.is_empty());
        // 乱序:第二帧先到只缓冲,不 ACK。
        let out = receiver.handle_file_data(20, "alice", frame(100, 100, false, 1));
        assert!(out.outgoing.is_empty());
        assert_eq!(receiver.received_bytes("file-1"), Some(0));
        // 第一帧到(attempt=0 旧端兼容):连续推进并排空缓冲,ACK=200。
        let out = receiver.handle_file_data(30, "alice", frame(0, 100, false, 0));
        assert_eq!(receiver.received_bytes("file-1"), Some(200));
        match &out.outgoing[0].envelope.payload {
            Some(Payload::FileDataAck(ack)) => assert_eq!(ack.acked_offset, 200),
            other => panic!("expected ack, got {other:?}"),
        }
        // 重复帧跳过;部分重叠帧裁剪前缀拼接。
        let out = receiver.handle_file_data(40, "alice", frame(0, 100, false, 1));
        assert!(out.outgoing.is_empty());
        receiver.handle_file_data(50, "alice", frame(150, 100, false, 1));
        assert_eq!(receiver.received_bytes("file-1"), Some(250));
        // 尾帧收齐校验落盘。
        let out = receiver.handle_file_data(60, "alice", frame(250, 50, true, 1));
        assert!(out
            .events
            .iter()
            .any(|e| matches!(e, TransferEvent::ReceiveFinished { .. })));
        assert_eq!(handle.lock().unwrap().data, data);
    }

    #[test]
    fn sha256_mismatch_discards_part() {
        let data = make_data(500);
        let mut receiver = TransferManager::default();
        let sink = MemorySink::new();
        let handle = sink.handle();
        let mut req = receive_req("file-1", &data, Box::new(sink));
        req.file_sha256 = Some(sha_hex(b"other content"));
        receiver.start_receive(0, req);
        let out = receiver.handle_file_data(
            10,
            "alice",
            FileData {
                file_id: "file-1".to_string(),
                offset: 0,
                data: data.clone(),
                last: true,
                attempt: 1,
                present: 0,
                unknown: Vec::new(),
            },
        );
        assert!(out.events.iter().any(|e| matches!(
            e,
            TransferEvent::ReceiveFailed {
                reason: TransferFailReason::Sha256Mismatch,
                ..
            }
        )));
        assert!(handle.lock().unwrap().discarded);
        assert!(!receiver.is_receiving("file-1"));
    }

    #[test]
    fn oversized_and_exceeding_frames_fail() {
        // 累计超过声明大小。
        let data = make_data(100);
        let mut receiver = TransferManager::default();
        let sink = MemorySink::new();
        let handle = sink.handle();
        receiver.start_receive(0, receive_req("file-1", &data, Box::new(sink)));
        let out = receiver.handle_file_data(
            10,
            "alice",
            FileData {
                file_id: "file-1".to_string(),
                offset: 0,
                data: make_data(101),
                last: false,
                attempt: 1,
                present: 0,
                unknown: Vec::new(),
            },
        );
        assert!(out.events.iter().any(|e| matches!(
            e,
            TransferEvent::ReceiveFailed {
                reason: TransferFailReason::ExceedsDeclared { .. },
                ..
            }
        )));
        assert!(handle.lock().unwrap().data.is_empty(), "frame must not land");

        // 单帧超限(声明足够大)。
        let big = make_data(MAX_ENVELOPE_FRAME_BYTES + 1);
        let mut receiver = TransferManager::default();
        receiver.start_receive(
            0,
            receive_req("file-2", &big, Box::new(MemorySink::new())),
        );
        let out = receiver.handle_file_data(
            10,
            "alice",
            FileData {
                file_id: "file-2".to_string(),
                offset: 0,
                data: big,
                last: false,
                attempt: 1,
                present: 0,
                unknown: Vec::new(),
            },
        );
        assert!(out.events.iter().any(|e| matches!(
            e,
            TransferEvent::ReceiveFailed {
                reason: TransferFailReason::FrameTooLarge { .. },
                ..
            }
        )));
    }

    #[test]
    fn declared_size_invalid_clears_part() {
        // 负声明。
        let mut receiver = TransferManager::default();
        let sink = MemorySink::new();
        let handle = sink.handle();
        let mut req = receive_req("file-1", &[], Box::new(sink));
        req.file_size = Some(-1);
        let out = receiver.start_receive(0, req);
        assert!(out.outgoing.is_empty());
        assert!(handle.lock().unwrap().discarded);
        // .part 超过声明。
        let sink = MemorySink::with_data(vec![0u8; 10]);
        let handle = sink.handle();
        let mut req = receive_req("file-2", &make_data(5), Box::new(sink));
        req.file_size = Some(5);
        let out = receiver.start_receive(0, req);
        assert!(out.events.iter().any(|e| matches!(
            e,
            TransferEvent::ReceiveFailed {
                reason: TransferFailReason::DeclaredSizeInvalid { .. },
                ..
            }
        )));
        assert!(handle.lock().unwrap().discarded);
    }

    #[test]
    fn cancel_semantics() {
        let data = make_data(200_000);
        let mut lp = Loop::new(TransferConfig::default());
        lp.sender
            .register_source("file-1", Arc::new(MemorySource::new(data.clone())));
        lp.receiver.start_receive(
            0,
            receive_req("file-1", &data, Box::new(MemorySink::new())),
        );
        // 本地取消:pending 状态 + Cancelled 进度 + FileCancel 信封。
        let out = lp.receiver.cancel_receive("file-1");
        assert!(out.events.iter().any(|e| matches!(
            e,
            TransferEvent::FileStateChanged {
                state: Message::FILE_STATE_PENDING,
                ..
            }
        )));
        assert!(matches!(
            &out.outgoing[0].envelope.payload,
            Some(Payload::FileCancel(_))
        ));
        assert!(!lp.receiver.is_receiving("file-1"));
        drop(out);

        // 对端取消停供源:fetch 后 cancel,后续 ACK 不再产帧。
        let out = lp.sender.handle_fetch_request(
            0,
            "bob",
            FileFetchRequest {
                file_id: "file-1".to_string(),
                offset: 0,
                attempt: 1,
                present: 0,
                unknown: Vec::new(),
            },
        );
        assert!(!out.outgoing.is_empty());
        assert!(lp.sender.is_serving("bob", "file-1"));
        lp.sender.handle_file_cancel("bob", "file-1");
        assert!(!lp.sender.is_serving("bob", "file-1"));
        let out = lp.sender.handle_file_data_ack(
            10,
            "bob",
            FileDataAck {
                file_id: "file-1".to_string(),
                acked_offset: 100_000,
                attempt: 1,
                present: 0,
                unknown: Vec::new(),
            },
        );
        assert!(out.outgoing.is_empty());

        // 对端取消同时取消本端接收(来源 peer 匹配时)。
        lp.receiver.start_receive(
            0,
            receive_req("file-1", &data, Box::new(MemorySink::new())),
        );
        let out = lp.receiver.handle_file_cancel("alice", "file-1");
        assert!(!lp.receiver.is_receiving("file-1"));
        assert!(out.events.iter().any(|e| matches!(
            e,
            TransferEvent::Progress(p) if p.state == ProgressState::Cancelled
        )));
    }

    #[test]
    fn serve_abort_paths() {
        let mut sender = TransferManager::default();
        // 源缺失:无帧,本地中止事件。
        let out = sender.handle_fetch_request(
            0,
            "bob",
            FileFetchRequest {
                file_id: "nope".to_string(),
                offset: 0,
                attempt: 1,
                present: 0,
                unknown: Vec::new(),
            },
        );
        assert!(out.outgoing.is_empty());
        assert!(matches!(
            out.events[0],
            TransferEvent::ServeAborted {
                reason: TransferFailReason::SourceMissing,
                ..
            }
        ));

        let data = make_data(500_000);
        sender.register_source("file-1", Arc::new(MemorySource::new(data)));
        let fetch = FileFetchRequest {
            file_id: "file-1".to_string(),
            offset: 0,
            attempt: 1,
            present: 0,
            unknown: Vec::new(),
        };
        // 帧未投递中止供源。
        let out = sender.handle_fetch_request(0, "bob", fetch.clone());
        let payload = out.outgoing[0].envelope.payload.clone().unwrap();
        let out = sender.note_undelivered(10, "bob", &payload);
        assert!(matches!(
            out.events[0],
            TransferEvent::ServeAborted {
                reason: TransferFailReason::Undelivered,
                ..
            }
        ));
        assert!(!sender.is_serving("bob", "file-1"));
        // ACK 超时中止供源。
        sender.handle_fetch_request(0, "bob", fetch);
        assert!(sender.tick(29_999).events.is_empty());
        let out = sender.tick(30_000);
        assert!(matches!(
            out.events[0],
            TransferEvent::ServeAborted {
                reason: TransferFailReason::AckTimeout,
                ..
            }
        ));
        assert!(!sender.is_serving("bob", "file-1"));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ll-transfer-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn part_file_resume_and_rename() {
        let dir = temp_dir("part");
        let data = make_data(150_000);
        let part_path = dir.join("file-1.part");
        fs::write(&part_path, &data[..60_000]).unwrap();
        let final_path = dir.join("inbox").join("f.bin");

        let mut lp = Loop::new(TransferConfig::default());
        lp.sender
            .register_source("file-1", Arc::new(MemorySource::new(data.clone())));
        let sink = PartFileSink::open(&part_path).unwrap();
        assert_eq!(sink.len(), 60_000);
        let mut req = receive_req("file-1", &data, Box::new(sink));
        req.final_path = final_path.clone();
        let out = lp.receiver.start_receive(0, req);
        match &out.outgoing[0].envelope.payload {
            Some(Payload::FileFetch(req)) => assert_eq!(req.offset, 60_000),
            other => panic!("expected fetch, got {other:?}"),
        }
        lp.route(out);
        assert!(lp.has_finished());
        assert_eq!(fs::read(&final_path).unwrap(), data);
        assert!(!part_path.exists(), ".part renamed away");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn part_file_vault_finish_and_name_claim() {
        let dir = temp_dir("vault");
        let data = make_data(10_000);
        let part_path = dir.join("file-1.part");
        fs::write(&part_path, &data).unwrap();
        let final_path = dir.join("f.bin");
        // 同名已存在 → 领取 "f (1).bin",vault 下存 .llenc。
        fs::write(&final_path, b"existing").unwrap();
        let vault = FileVault::from_key([7u8; 32]);
        let mut sink = PartFileSink::open(&part_path).unwrap();
        let stored = sink.finish(&final_path, Some(&vault), 0).unwrap();
        assert_eq!(stored, dir.join("f (1).bin.llenc"));
        assert!(!part_path.exists());
        let plain_path = dir.join("plain.bin");
        vault.decrypt_file(&stored, &plain_path).unwrap();
        assert_eq!(fs::read(&plain_path).unwrap(), data);
        fs::remove_dir_all(&dir).unwrap();
    }
}
