//! discovery 设备发现(阶段 5):与 Dart
//! `core/lib/src/discovery/discovery.dart` 的协议与状态机逐项对齐,
//! 线协议零变更。
//!
//! 形态为 sans-IO:本模块不持有 socket / timer。平台壳负责:
//! - UDP socket 绑定/组播加入/广播开关、网卡枚举与子网掩码获取
//! (Dart `_interfaceMasks` 的 ipconfig / /proc/net/route 解析);
//! - 定时器:宣告 [`DEFAULT_ANNOUNCE_INTERVAL_MS`],扫描
//! [`DEFAULT_SCAN_INTERVAL_MS`],过期检测间隔 = 宣告间隔,
//! 网卡监测 + 接收看门狗 10s;
//! - 入向报文串行化处理(重放判定依赖 ts 单调,乱序会误杀/误放),
//! 未认证排队上限 [`MAX_PENDING_DATAGRAMS`],超出丢弃;
//! - 把收到的报文交给 [`DiscoveryTracker::handle_datagram`],按结果
//! 更新 UI;`reply_due` 时用 [`build_announce`] 新建报文单播回
//! 来源 `host:src_port`(双向可见);手动 probe 即向目标单播一份
//! announce 报文。
//!
//! 安全模型与 Dart v2 一致:宣告必须携带证书 DER + ECDSA 签名,
//! 签名覆盖 `timestamp_ms` 大端 8 字节 + DeviceInfo 序列化
//! (见 [`announce_message`])。不使用本机 wall-clock 做新鲜度硬
//! 门槛(热点/无网环境时钟可差数分钟):重放由"同一身份的时间戳
//! 必须严格递增"抑制,在线状态由本机 lastSeen + TTL
//! (宣告间隔 × 4)判定。
//!
//! protobuf 编解码规则与 [`crate::proto`] 相同(proto3 默认省略、
//! 未知字段保留原始字节并在重编码时附于已知字段之后、奇异字段
//! last-wins、字符串 UTF-8 校验);因 proto 模块的写出/读入原语
//! 未公开,本模块内复制了一份最小实现,后续可抽 `pub(crate)` 去重。
//! 字段号严格按 proto/littlelaw.proto 的 DeviceInfo /
//! DiscoveryPacket。

use std::collections::HashMap;

use crate::error::{Error, Result};
use crate::identity::{fingerprint_of_cert_der, Identity};

/// 发现 UDP 端口(组播/广播/扫描目标端口)。
pub const DEFAULT_DISCOVERY_PORT: u16 = 47521;
/// 组播组地址。
pub const DEFAULT_MULTICAST_GROUP: &str = "239.255.42.99";
/// 协议指纹 "LLAW",不匹配直接丢弃。
pub const MAGIC: u32 = 0x4C4C_4157;
/// v2:宣告必须携带证书 DER + ECDSA 签名;v1 明文无签名已弃用。
pub const PROTOCOL_VERSION: &str = "2";
/// 固定宣告间隔(不做空闲退避,可靠性优先)。
pub const DEFAULT_ANNOUNCE_INTERVAL_MS: i64 = 3_000;
/// 子网扫描间隔。
pub const DEFAULT_SCAN_INTERVAL_MS: i64 = 15_000;
/// 网卡监测 + 接收看门狗间隔。
pub const NET_WATCH_INTERVAL_MS: i64 = 10_000;
/// 接收看门狗静默阈值:应有流量却 90s 无合法报文判定 socket 失聪。
pub const WATCHDOG_SILENCE_MS: i64 = 90_000;
/// 未认证报文排队上限(壳侧串行队列用,防验签队列成 DoS 放大器)。
pub const MAX_PENDING_DATAGRAMS: usize = 64;
/// 在线 TTL = 宣告间隔 × 本倍数。
pub const EXPIRY_TTL_MULTIPLIER: i64 = 4;

// ------------------------------------------------------------ 写出原语

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn put_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    put_varint(out, ((field as u64) << 3) | wire as u64);
}

fn put_len_delim(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_tag(out, field, 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_i64(out: &mut Vec<u8>, field: u32, v: i64) {
    if v != 0 {
        put_tag(out, field, 0);
        put_varint(out, v as u64);
    }
}

fn put_i32(out: &mut Vec<u8>, field: u32, v: i32) {
    if v != 0 {
        put_tag(out, field, 0);
        // 符号扩展到 64 位:负数写满 10 字节,与 Dart 一致。
        put_varint(out, v as i64 as u64);
    }
}

fn put_fixed32(out: &mut Vec<u8>, field: u32, v: u32) {
    if v != 0 {
        put_tag(out, field, 5);
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn put_str(out: &mut Vec<u8>, field: u32, v: &str) {
    if !v.is_empty() {
        put_len_delim(out, field, v.as_bytes());
    }
}

fn put_bytes(out: &mut Vec<u8>, field: u32, v: &[u8]) {
    if !v.is_empty() {
        put_len_delim(out, field, v);
    }
}

// ------------------------------------------------------------ 读入原语

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    fn eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn read_varint(&mut self) -> Result<u64> {
        let mut v: u64 = 0;
        for i in 0..10 {
            let Some(&b) = self.buf.get(self.pos) else {
                return Err(Error::Format("proto: truncated varint"));
            };
            self.pos += 1;
            if i == 9 && b > 1 {
                // 第 10 字节只剩 1 个有效位,超出即溢出(含续位)。
                return Err(Error::Format("proto: varint overflow"));
            }
            v |= ((b & 0x7f) as u64) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        unreachable!("10th byte with continuation bit is rejected above")
    }

    /// 读 tag,返回 (字段号, wire type);非法组合在此统一拦截。
    fn read_tag(&mut self) -> Result<(u32, u8)> {
        let v = self.read_varint()?;
        if v > u32::MAX as u64 {
            return Err(Error::Format("proto: tag overflow"));
        }
        let field = (v >> 3) as u32;
        let wire = (v & 7) as u8;
        if field == 0 {
            return Err(Error::Format("proto: field number 0"));
        }
        if field > 536_870_911 {
            return Err(Error::Format("proto: field number out of range"));
        }
        if !matches!(wire, 0 | 1 | 2 | 5) {
            return Err(Error::Format("proto: invalid wire type"));
        }
        Ok((field, wire))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.read_varint()?;
        let rest = (self.buf.len() - self.pos) as u64;
        if len > rest {
            return Err(Error::Format("proto: truncated length-delimited field"));
        }
        let start = self.pos;
        self.pos += len as usize;
        Ok(&self.buf[start..self.pos])
    }

    fn read_string(&mut self) -> Result<String> {
        let bytes = self.read_bytes()?;
        match std::str::from_utf8(bytes) {
            Ok(s) => Ok(s.to_owned()),
            Err(_) => Err(Error::Format("proto: invalid utf-8 in string field")),
        }
    }

    fn read_fixed32(&mut self) -> Result<u32> {
        if self.buf.len() - self.pos < 4 {
            return Err(Error::Format("proto: truncated fixed-width field"));
        }
        let v = u32::from_le_bytes(
            self.buf[self.pos..self.pos + 4]
                .try_into()
                .expect("4 bytes"),
        );
        self.pos += 4;
        Ok(v)
    }

    /// 跳过一个未知字段的值(wire type 已由 read_tag 校验)。
    fn skip(&mut self, wire: u8) -> Result<()> {
        match wire {
            0 => {
                self.read_varint()?;
            }
            1 => self.advance(8)?,
            2 => {
                self.read_bytes()?;
            }
            5 => self.advance(4)?,
            _ => return Err(Error::Format("proto: invalid wire type")),
        }
        Ok(())
    }

    fn advance(&mut self, n: usize) -> Result<()> {
        if self.buf.len() - self.pos < n {
            return Err(Error::Format("proto: truncated fixed-width field"));
        }
        self.pos += n;
        Ok(())
    }
}

// ------------------------------------------------------------ DeviceInfo

/// 设备身份信息(proto DeviceInfo,字段 1..=8)。
///
/// 宣告中只填配对必需字段:platform / device_model 为空(隐私元
/// 数据,配对后才交换),cert_der 亦为空——证书走
/// [`DiscoveryPacket::cert_der`]。cert_der 字段供配对请求携带。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    /// 自签证书 DER 的 SHA-256,hex 小写。
    pub cert_fingerprint: String,
    /// 对端 gRPC 服务端口。
    pub port: i32,
    pub protocol_version: String,
    pub device_model: String,
    pub cert_der: Vec<u8>,
    /// 未知字段原始字节(tag + 值),重编码时附于已知字段之后。
    pub unknown: Vec<u8>,
}

impl DeviceInfo {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.device_id);
        put_str(&mut out, 2, &self.device_name);
        put_str(&mut out, 3, &self.platform);
        put_str(&mut out, 4, &self.cert_fingerprint);
        put_i32(&mut out, 5, self.port);
        put_str(&mut out, 6, &self.protocol_version);
        put_str(&mut out, 7, &self.device_model);
        put_bytes(&mut out, 8, &self.cert_der);
        out.extend_from_slice(&self.unknown);
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut msg = Self::default();
        let mut r = Reader::new(data);
        while !r.eof() {
            let start = r.pos;
            let (field, wire) = r.read_tag()?;
            match (field, wire) {
                (1, 2) => msg.device_id = r.read_string()?,
                (2, 2) => msg.device_name = r.read_string()?,
                (3, 2) => msg.platform = r.read_string()?,
                (4, 2) => msg.cert_fingerprint = r.read_string()?,
                (5, 0) => msg.port = r.read_varint()? as i32,
                (6, 2) => msg.protocol_version = r.read_string()?,
                (7, 2) => msg.device_model = r.read_string()?,
                (8, 2) => msg.cert_der = r.read_bytes()?.to_vec(),
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }

    /// 子消息重复出现时的合并(Dart `mergeFromBuffer` 语义):
    /// other 中非默认值的字段覆盖本端,未知字段拼接。显式写出的
    /// 默认值在 Dart 侧有 presence 位可覆盖旧值,本实现不保留
    /// presence,此类报文(合法发送方不会产生)结果可能不同。
    fn merge_from(&mut self, other: DeviceInfo) {
        if !other.device_id.is_empty() {
            self.device_id = other.device_id;
        }
        if !other.device_name.is_empty() {
            self.device_name = other.device_name;
        }
        if !other.platform.is_empty() {
            self.platform = other.platform;
        }
        if !other.cert_fingerprint.is_empty() {
            self.cert_fingerprint = other.cert_fingerprint;
        }
        if other.port != 0 {
            self.port = other.port;
        }
        if !other.protocol_version.is_empty() {
            self.protocol_version = other.protocol_version;
        }
        if !other.device_model.is_empty() {
            self.device_model = other.device_model;
        }
        if !other.cert_der.is_empty() {
            self.cert_der = other.cert_der;
        }
        self.unknown.extend_from_slice(&other.unknown);
    }
}

// ------------------------------------------------------------ DiscoveryPacket

/// UDP 发现报文(proto DiscoveryPacket,字段 1..=5),序列化后作
/// UDP payload 直接发送。`device` 为 `None` 表示字段缺席(Dart
/// 侧读作默认 DeviceInfo,protocol_version 为空,校验时丢弃);
/// `Some(默认)` 则编码为空子消息,保留存在性。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiscoveryPacket {
    /// fixed32 协议指纹,合法宣告为 [`MAGIC`]。
    pub magic: u32,
    pub device: Option<DeviceInfo>,
    pub timestamp_ms: i64,
    /// 宣告者证书 DER(接收方取公钥验签,防伪造)。
    pub cert_der: Vec<u8>,
    /// ECDSA-P256(SHA-256([`announce_message`])) r||s 64B。
    pub signature: Vec<u8>,
    /// 未知字段原始字节(tag + 值),重编码时附于已知字段之后。
    pub unknown: Vec<u8>,
}

impl DiscoveryPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_fixed32(&mut out, 1, self.magic);
        if let Some(device) = &self.device {
            put_len_delim(&mut out, 2, &device.encode());
        }
        put_i64(&mut out, 3, self.timestamp_ms);
        put_bytes(&mut out, 4, &self.cert_der);
        put_bytes(&mut out, 5, &self.signature);
        out.extend_from_slice(&self.unknown);
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut msg = Self::default();
        let mut r = Reader::new(data);
        while !r.eof() {
            let start = r.pos;
            let (field, wire) = r.read_tag()?;
            match (field, wire) {
                (1, 5) => msg.magic = r.read_fixed32()?,
                (2, 2) => {
                    let parsed = DeviceInfo::decode(r.read_bytes()?)?;
                    match &mut msg.device {
                        Some(existing) => existing.merge_from(parsed),
                        None => msg.device = Some(parsed),
                    }
                }
                (3, 0) => msg.timestamp_ms = r.read_varint()? as i64,
                (4, 2) => msg.cert_der = r.read_bytes()?.to_vec(),
                (5, 2) => msg.signature = r.read_bytes()?.to_vec(),
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

// ------------------------------------------------------------ 宣告构建

/// 验签摘要输入:8 字节大端时间戳 + DeviceInfo 序列化,与 Dart
/// `_announceMessage` 逐字节一致。签名覆盖 timestamp + 全部
/// DeviceInfo,改任何字段即失效。注意入向验签用的是解析后
/// DeviceInfo 的重编码(与 Dart `packet.device.writeToBuffer()`
/// 一致:默认值省略、未知字段保留并移至末尾),不是报文中的
/// 原始子串。
pub fn announce_message(timestamp_ms: i64, device_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + device_bytes.len());
    out.extend_from_slice(&timestamp_ms.to_be_bytes());
    out.extend_from_slice(device_bytes);
    out
}

/// 宣告携带的 DeviceInfo:只带配对必需字段,platform /
/// device_model / cert_der 留空(精简披露,与 Dart `_buildPacket`
/// 一致)。`grpc_port` 为当前 gRPC 监听端口——引擎自愈重启后
/// 端口可能变化,壳侧每次宣告须传最新值,否则对端连旧端口被拒。
pub fn announce_device_info(identity: &Identity, grpc_port: i32) -> DeviceInfo {
    DeviceInfo {
        device_id: identity.device_id.clone(),
        device_name: identity.device_name.clone(),
        platform: String::new(),
        cert_fingerprint: identity.fingerprint.clone(),
        port: grpc_port,
        protocol_version: PROTOCOL_VERSION.to_string(),
        device_model: String::new(),
        cert_der: Vec::new(),
        unknown: Vec::new(),
    }
}

/// 构建一份签名宣告报文(结构化形态)。`timestamp_ms` 由壳侧
/// 传入本机当前毫秒(同机多路宣告/回执/扫描各建一份,时间戳
/// 递增靠真实时钟;同毫秒重复构建的报文对端按重放丢弃,与
/// Dart 行为一致)。
pub fn build_announce_packet(
    identity: &Identity,
    grpc_port: i32,
    timestamp_ms: i64,
) -> Result<DiscoveryPacket> {
    let device = announce_device_info(identity, grpc_port);
    let signature = identity
        .sign_message(&announce_message(timestamp_ms, &device.encode()))?
        .to_vec();
    Ok(DiscoveryPacket {
        magic: MAGIC,
        device: Some(device),
        timestamp_ms,
        cert_der: identity.cert_der()?,
        signature,
        unknown: Vec::new(),
    })
}

/// 构建一份签名宣告报文的 UDP payload 字节。
pub fn build_announce(identity: &Identity, grpc_port: i32, timestamp_ms: i64) -> Result<Vec<u8>> {
    Ok(build_announce_packet(identity, grpc_port, timestamp_ms)?.encode())
}

// ------------------------------------------------------------ 入向校验

/// 入向报文被丢弃的原因。Dart 侧一律静默丢弃;这里分开返回
/// 供壳侧日志/诊断,处理口径(丢弃且不刷新任何状态)不变。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// protobuf 解析失败。
    Unparseable,
    /// magic 不匹配。
    BadMagic,
    /// protocol_version 不是 [`PROTOCOL_VERSION`](含 device 缺席)。
    BadProtocolVersion,
    /// device_id 为空。
    EmptyDeviceId,
    /// 自身宣告(device_id 与本机相同),防自发现。
    SelfAnnouncement,
    /// device.port 不在 1..=65535。
    BadPort,
    /// timestamp_ms <= 0。
    NonPositiveTimestamp,
    /// cert_der 或 signature 为空(v1 明文降级通道)。
    MissingCertOrSignature,
    /// device.cert_fingerprint!= SHA256(cert_der) hex
    /// (空指纹亦在此被拒,不作降级通道)。
    FingerprintMismatch,
    /// 该 device_id 已绑定其他证书指纹:冒名宣告丢弃且不刷新
    /// lastSeen,否则冒名者可长期占据条目让真实设备进不来。
    /// 条目过期移除后绑定解除(重新 TOFU)。
    FingerprintChanged,
    /// ECDSA 验签失败(含证书不可解析、签名长度非 64)。
    BadSignature,
    /// timestamp_ms 不大于该身份已接受的最大时间戳:重放/旧
    /// 报文,不刷新在线状态。
    ReplayOrStaleTimestamp,
}

/// 验签前的无状态检查(顺序与 Dart `_handleDatagram` 一致),
/// 返回通过检查的 DeviceInfo 引用。
fn pre_verify_checks<'a>(
    packet: &'a DiscoveryPacket,
    own_device_id: &str,
) -> std::result::Result<&'a DeviceInfo, RejectReason> {
    if packet.magic != MAGIC {
        return Err(RejectReason::BadMagic);
    }
    // device 缺席时 Dart 读作默认 DeviceInfo,版本为空即被拒。
    let Some(device) = &packet.device else {
        return Err(RejectReason::BadProtocolVersion);
    };
    if device.protocol_version != PROTOCOL_VERSION {
        return Err(RejectReason::BadProtocolVersion);
    }
    if device.device_id.is_empty() {
        return Err(RejectReason::EmptyDeviceId);
    }
    if device.device_id == own_device_id {
        return Err(RejectReason::SelfAnnouncement);
    }
    if device.port <= 0 || device.port > 65535 {
        return Err(RejectReason::BadPort);
    }
    if packet.timestamp_ms <= 0 {
        return Err(RejectReason::NonPositiveTimestamp);
    }
    if packet.cert_der.is_empty() || packet.signature.is_empty() {
        return Err(RejectReason::MissingCertOrSignature);
    }
    if device.cert_fingerprint != fingerprint_of_cert_der(&packet.cert_der) {
        return Err(RejectReason::FingerprintMismatch);
    }
    Ok(device)
}

fn check_signature(packet: &DiscoveryPacket, device: &DeviceInfo) -> bool {
    let msg = announce_message(packet.timestamp_ms, &device.encode());
    Identity::verify_with_cert_der(&packet.cert_der, &msg, &packet.signature)
}

/// 无状态校验一份已解析的宣告报文:magic / 版本 / 非自身 /
/// ID 与端口合法 / 时间戳为正 / 证书指纹与 device 一致 /
/// ECDSA 验签。不含状态相关检查(指纹绑定
/// [`RejectReason::FingerprintChanged`] 与重放
/// [`RejectReason::ReplayOrStaleTimestamp`]),完整入向处理走
/// [`DiscoveryTracker::handle_datagram`]。
pub fn verify_announce(
    packet: &DiscoveryPacket,
    own_device_id: &str,
) -> std::result::Result<(), RejectReason> {
    let device = pre_verify_checks(packet, own_device_id)?;
    if !check_signature(packet, device) {
        return Err(RejectReason::BadSignature);
    }
    Ok(())
}

// ------------------------------------------------------------ peer 跟踪表

/// 发现到的局域网设备。`port` 为对端 gRPC 端口(取自
/// DeviceInfo.port),`host` 为报文来源 IP;重复宣告刷新全部
/// 字段(DHCP/换网/端口退化后立即改用新地址)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub info: DeviceInfo,
    pub host: String,
    pub port: i32,
    /// 本机收到其最近一份合法报文的时刻(毫秒)。
    pub last_seen_ms: i64,
}

impl DiscoveredDevice {
    pub fn device_id(&self) -> &str {
        &self.info.device_id
    }
}

/// [`DiscoveryTracker::handle_datagram`] 的结果。Dart 侧接受
/// 即经 devices 流发出该设备(无论是否变化),拒绝即静默丢弃;
/// 这里额外标出 is_new / address_changed 供壳侧区分
/// 出现/刷新/地址变化事件,address_changed 指 host 或 gRPC
/// 端口与上一条目不同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatagramOutcome {
    Accepted {
        device: DiscoveredDevice,
        is_new: bool,
        address_changed: bool,
        /// 应向来源端点单播回执一份新宣告(限频:同一
        /// host:src_port 宣告间隔内只回一次,防回环风暴)。
        reply_due: bool,
    },
    Rejected(RejectReason),
}

/// peer 跟踪表 + 入向校验状态机(sans-IO 版 DiscoveryService
/// 接收侧)。条目按首次发现顺序保存(与 Dart LinkedHashMap
/// 迭代顺序一致),`current` / 过期事件均按此顺序。
pub struct DiscoveryTracker {
    own_device_id: String,
    announce_interval_ms: i64,
    devices: Vec<DiscoveredDevice>,
    /// 每身份已接受的最大报文时间戳(重放抑制),过期时清除。
    last_packet_timestamp_ms: HashMap<String, i64>,
    /// 回执限频表,key = "host:src_port";与 Dart 一致不清理
    /// (条目数受局域网端点数约束,stop/reset 时清空)。
    reply_cache: HashMap<String, i64>,
    /// 最近一次收到合法报文的时刻(接收看门狗依据),0 = 未启动。
    last_recv_any_ms: i64,
}

impl DiscoveryTracker {
    pub fn new(own_device_id: impl Into<String>) -> Self {
        Self::with_announce_interval_ms(own_device_id, DEFAULT_ANNOUNCE_INTERVAL_MS)
    }

    /// `announce_interval_ms` 同时决定过期 TTL(×
    /// [`EXPIRY_TTL_MULTIPLIER`])与回执限频窗口,与 Dart
    /// announceInterval 一参多用一致。
    pub fn with_announce_interval_ms(
        own_device_id: impl Into<String>,
        announce_interval_ms: i64,
    ) -> Self {
        DiscoveryTracker {
            own_device_id: own_device_id.into(),
            announce_interval_ms,
            devices: Vec::new(),
            last_packet_timestamp_ms: HashMap::new(),
            reply_cache: HashMap::new(),
            last_recv_any_ms: 0,
        }
    }

    /// 服务启动时调用:看门狗静默计时从启动时刻起算
    /// (Dart start() 置 _lastRecvAnyMs = now)。
    pub fn note_started(&mut self, now_ms: i64) {
        self.last_recv_any_ms = now_ms;
    }

    /// 服务停止时调用:清空条目/重放表/回执表,看门狗计时清零
    /// (Dart stop() 语义;之后可重新 note_started)。
    pub fn reset(&mut self) {
        self.devices.clear();
        self.last_packet_timestamp_ms.clear();
        self.reply_cache.clear();
        self.last_recv_any_ms = 0;
    }

    /// 当前在线设备快照(首次发现顺序)。
    pub fn current(&self) -> Vec<DiscoveredDevice> {
        self.devices.clone()
    }

    pub fn get(&self, device_id: &str) -> Option<&DiscoveredDevice> {
        self.devices.iter().find(|d| d.device_id() == device_id)
    }

    /// 最近一次收到合法报文的时刻(0 = 未启动/已停止)。
    pub fn last_recv_any_ms(&self) -> i64 {
        self.last_recv_any_ms
    }

    /// 处理一份入向 UDP 报文。`host` / `src_port` 为来源端点,
    /// `now_ms` 为本机当前毫秒。检查顺序与 Dart
    /// `_handleDatagram` 逐项一致;任何拒绝都不刷新条目、
    /// 重放表与看门狗(伪造/损坏流量不能掩盖 socket 失聪)。
    /// 壳侧须串行调用(见模块文档)。
    pub fn handle_datagram(
        &mut self,
        data: &[u8],
        host: &str,
        src_port: u16,
        now_ms: i64,
    ) -> DatagramOutcome {
        let packet = match DiscoveryPacket::decode(data) {
            Ok(p) => p,
            Err(_) => return DatagramOutcome::Rejected(RejectReason::Unparseable),
        };
        let device = match pre_verify_checks(&packet, &self.own_device_id) {
            Ok(d) => d.clone(),
            Err(reason) => return DatagramOutcome::Rejected(reason),
        };
        let id = device.device_id.clone();
        // deviceId 绑定首次可信指纹(条目存续期间)。
        if let Some(existing) = self.get(&id) {
            if existing.info.cert_fingerprint != device.cert_fingerprint {
                return DatagramOutcome::Rejected(RejectReason::FingerprintChanged);
            }
        }
        if !check_signature(&packet, &device) {
            return DatagramOutcome::Rejected(RejectReason::BadSignature);
        }
        // 同一报文经组播/广播/扫描重复到达只处理一次;不要求
        // 两端 wall-clock 一致,只要求同一身份 ts 严格递增。
        if let Some(&last) = self.last_packet_timestamp_ms.get(&id) {
            if packet.timestamp_ms <= last {
                return DatagramOutcome::Rejected(RejectReason::ReplayOrStaleTimestamp);
            }
        }

        self.last_packet_timestamp_ms
            .insert(id.clone(), packet.timestamp_ms);
        self.last_recv_any_ms = now_ms;
        let discovered = DiscoveredDevice {
            port: device.port,
            info: device,
            host: host.to_string(),
            last_seen_ms: now_ms,
        };
        let (is_new, address_changed) = match self.devices.iter_mut().find(|d| d.device_id() == id)
        {
            Some(existing) => {
                let changed = existing.host != discovered.host || existing.port != discovered.port;
                *existing = discovered.clone();
                (false, changed)
            }
            None => {
                self.devices.push(discovered.clone());
                (true, false)
            }
        };

        // 对来源端点回执一次,保证扫描方/被扫方互相可见。
        // key 含源端口:同机多实例/NAT 后多端点不互相吞回执。
        // 缺省上次回执为 0,与 Dart `?? 0` 一致。
        let reply_key = format!("{host}:{src_port}");
        let last_reply = self.reply_cache.get(&reply_key).copied().unwrap_or(0);
        let reply_due = now_ms - last_reply > self.announce_interval_ms;
        if reply_due {
            self.reply_cache.insert(reply_key, now_ms);
        }

        DatagramOutcome::Accepted {
            device: discovered,
            is_new,
            address_changed,
            reply_due,
        }
    }

    /// 过期检测(壳侧按宣告间隔周期调用):`now - last_seen >
    /// TTL`(严格大于)判定离开,移除条目并清除其重放记录
    /// (之后同时间戳报文可重新接受、指纹可重新绑定)。
    /// 返回过期 device_id 列表(首次发现顺序),壳侧据此从
    /// 发现列表移除并标记离线。
    pub fn expire_stale(&mut self, now_ms: i64) -> Vec<String> {
        let ttl = self
            .announce_interval_ms
            .saturating_mul(EXPIRY_TTL_MULTIPLIER);
        let mut expired = Vec::new();
        self.devices.retain(|d| {
            let stale = now_ms - d.last_seen_ms > ttl;
            if stale {
                expired.push(d.device_id().to_string());
            }
            !stale
        });
        for id in &expired {
            self.last_packet_timestamp_ms.remove(id);
        }
        expired
    }

    /// 接收看门狗判定并打标:已启动、应有流量(存在已配对
    /// 设备,由壳侧注入判定),但 [`WATCHDOG_SILENCE_MS`] 内
    /// 无合法报文 → 返回 true,壳侧应重建 socket;同时把静默
    /// 计时重置为 now 防重建期间重复触发(Dart
    /// `_watchdogSweep` 语义)。孤立设备长期静默正常,
    /// `expect_traffic` 为 false 时永不触发。
    pub fn check_watchdog(&mut self, now_ms: i64, expect_traffic: bool) -> bool {
        if self.last_recv_any_ms <= 0 || !expect_traffic {
            return false;
        }
        if now_ms - self.last_recv_any_ms > WATCHDOG_SILENCE_MS {
            self.last_recv_any_ms = now_ms;
            return true;
        }
        false
    }
}

// ------------------------------------------------------------ 子网扫描纯函数

/// 点分四段 → u32(大端序数值)。段数不为 4 或任一段非法
/// (非数字/超 255)返回 0;Dart `_addrToInt` 段数不为 4 返回
/// 0、非法段抛 FormatException 由调用方捕获,此处统一归 0
/// (合法 IPv4 输入结果逐位一致)。
pub fn addr_to_int(s: &str) -> u32 {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return 0;
    }
    let mut v: u32 = 0;
    for p in parts {
        // Dart int.parse 接受前导 +/-,此处按严格十进制段解析。
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return 0;
        }
        match p.parse::<u32>() {
            Ok(n) if n <= 255 => v = (v << 8) | n,
            _ => return 0,
        }
    }
    v
}

/// u32 → 点分四段。
pub fn int_to_addr(v: u32) -> String {
    format!(
        "{}.{}.{}.{}",
        (v >> 24) & 0xFF,
        (v >> 16) & 0xFF,
        (v >> 8) & 0xFF,
        v & 0xFF
    )
}

/// 子网掩码 → 前缀长度,与 Dart `_maskToPrefix` 逐位一致:
/// 自高位起数连续 1,遇 0 且已数到 1 即停;高位为 0 时跳过
/// 继续数(故 0.0.0.255 得 8、非连续掩码按首段连续 1 计)。
pub fn mask_to_prefix(mask: &str) -> u32 {
    let v = addr_to_int(mask);
    let mut n = 0;
    for i in (0..32).rev() {
        if v & (1u32 << i) != 0 {
            n += 1;
        } else if n > 0 {
            break;
        }
    }
    n
}

/// 计算单个接口的扫描范围 (网络基址, 主机位数),默认上限
/// 主机位 10(即大于 /22 的网段只扫本机所在 /22)。
pub fn scan_range_for_address(address: &str, prefix: i32) -> (u32, u32) {
    scan_range_for_address_capped(address, prefix, 10)
}

/// 同 [`scan_range_for_address`],显式给主机位上限
/// (纯单播平台传 12,即 /20;其余 10,即 /22)。
///
/// 与 Dart `scanRangeForAddress` 逐项一致:上限钳制到 2..=12,
/// 主机位 `(32 - prefix)` 钳制到 2..=32(故 /31、/32 仍按
/// /30 扫);主机位超上限时按上限重新对齐基址——扫的是
/// 的钳制网段,不是大网段的中间窗口
/// (如 192.168.32.197/20 默认扫 192.168.32.0/22)。
pub fn scan_range_for_address_capped(address: &str, prefix: i32, max_host_bits: i32) -> (u32, u32) {
    let ip = addr_to_int(address);
    let cap = max_host_bits.clamp(2, 12) as u32;
    let mut host_bits = (32i64 - prefix as i64).clamp(2, 32) as u32;
    let mut base = ip & host_mask(host_bits);
    if host_bits > cap {
        host_bits = cap;
        base = ip & host_mask(host_bits);
    }
    (base, host_bits)
}

fn host_mask(host_bits: u32) -> u32 {
    // Dart (0xFFFFFFFF << hostBits) & 0xFFFFFFFF;host_bits=32 时为 0。
    if host_bits >= 32 {
        0
    } else {
        u32::MAX << host_bits
    }
}

/// 扫描范围内的目标地址序列:排除网络地址与广播地址
/// (Dart `_scanSubnet` 的 `base+1.. base+total-1` 左闭右开)。
/// 壳侧逐个单播宣告报文,小步快走防交换机丢弃
/// (Dart 每 32 个停 5ms),任一目标发送失败不中断整轮。
pub fn scan_targets(base: u32, host_bits: u32) -> impl Iterator<Item = u32> {
    let total: u64 = 1u64 << host_bits.min(32);
    let start = base as u64 + 1;
    let end = base as u64 + total - 1;
    (start..end).map(|v| v as u32)
}

/// 本机各 IPv4 地址的扫描范围列表(sans-IO 版
/// `_localScanRanges`):`addresses` 为壳侧枚举的非回环 IPv4
/// 地址,`masks` 为地址→掩码表(可空)。有掩码且前缀在
/// 8..=32 时按真实掩码,否则回退本机所在网段——纯单播平台
/// (`unicast_only`,iOS/macOS 无组播/广播兜底)回退 /20 且
/// 上限主机位 12,其余回退 /22 且上限 10。结果去重保序;
/// `include_loopback_scan` 时首项为 (127.0.0.0, 8)(测试用,
/// 不受上限钳制,与 Dart 一致)。
pub fn local_scan_ranges(
    addresses: &[&str],
    masks: &HashMap<String, String>,
    unicast_only: bool,
    include_loopback_scan: bool,
) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut push = |range: (u32, u32)| {
        if !out.contains(&range) {
            out.push(range);
        }
    };
    if include_loopback_scan {
        push((addr_to_int("127.0.0.0"), 8));
    }
    let max_host_bits = if unicast_only { 12 } else { 10 };
    for &a in addresses {
        if let Some(mask) = masks.get(a) {
            let prefix = mask_to_prefix(mask);
            if (8..=32).contains(&prefix) {
                push(scan_range_for_address_capped(
                    a,
                    prefix as i32,
                    max_host_bits,
                ));
                continue;
            }
        }
        push(scan_range_for_address_capped(
            a,
            if unicast_only { 20 } else { 22 },
            max_host_bits,
        ));
    }
    out
}

/// 定向广播地址列表(sans-IO 版 `_broadcastAddresses`):
/// 有掩码且前缀 >= 8 时按真实掩码算广播地址,否则按 /24
/// 假定取 a.b.c.255;末尾补受限广播 255.255.255.255
/// (已在列表中则不重复补)。条目不去重,与 Dart 一致。
pub fn broadcast_addresses(addresses: &[&str], masks: &HashMap<String, String>) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for &addr in addresses {
        if let Some(mask) = masks.get(addr) {
            if mask_to_prefix(mask) >= 8 {
                let bcast = addr_to_int(addr) | (!addr_to_int(mask));
                result.push(int_to_addr(bcast));
                continue;
            }
        }
        let parts: Vec<&str> = addr.split('.').collect();
        if parts.len() != 4 {
            continue;
        }
        result.push(format!("{}.{}.{}.255", parts[0], parts[1], parts[2]));
    }
    if !result.iter().any(|a| a == "255.255.255.255") {
        result.push("255.255.255.255".to_string());
    }
    result
}

/// 解析额外发现目标 "host:port"(手动添加/同机测试):以最后
/// 一个 ':' 切分,冒号缺失或在首位返回 None;端口解析失败
/// 回退 `discovery_port`(与 Dart `int.tryParse(...)??
/// discoveryPort` 一致;端口数值范围由壳侧发送时校验)。
pub fn parse_extra_target(target: &str, discovery_port: u16) -> Option<(String, i32)> {
    let idx = target.rfind(':')?;
    if idx == 0 {
        return None;
    }
    let host = &target[..idx];
    let port = target[idx + 1..]
        .parse::<i32>()
        .unwrap_or(discovery_port as i32);
    Some((host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{build_cert_der, cert_pem_encode, key_pem_encode};

    /// 固定标量 1 造身份(证书构建确定性,无需随机源/落盘)。
    fn test_identity(device_id: &str, name: &str, scalar_last: u8) -> Identity {
        let mut scalar = [0u8; 32];
        scalar[31] = scalar_last;
        let cert_der = build_cert_der(&scalar, device_id, 1_700_000_000_000, 1_700_000_000)
            .expect("build cert");
        Identity {
            device_id: device_id.to_string(),
            device_name: name.to_string(),
            device_model: "TestModel".to_string(),
            cert_pem: cert_pem_encode(&cert_der),
            key_pem: key_pem_encode(&scalar).expect("key pem"),
            fingerprint: fingerprint_of_cert_der(&cert_der),
        }
    }

    fn peer_identity() -> Identity {
        test_identity("peer-0001", "Peer", 1)
    }

    #[test]
    fn device_info_roundtrip_all_fields() {
        let info = DeviceInfo {
            device_id: "id-1".into(),
            device_name: "名称".into(),
            platform: "ios".into(),
            cert_fingerprint: "ab".repeat(32),
            port: 47520,
            protocol_version: "2".into(),
            device_model: "iPhone".into(),
            cert_der: vec![0x30, 0x03, 0x02, 0x01, 0x05],
            unknown: Vec::new(),
        };
        let bytes = info.encode();
        assert_eq!(DeviceInfo::decode(&bytes).unwrap(), info);
        // 字段号升序:首字节为字段 1 的 tag(0x0A)。
        assert_eq!(bytes[0], 0x0A);
    }

    #[test]
    fn defaults_omitted_and_negative_port_ten_byte_varint() {
        assert_eq!(DeviceInfo::default().encode(), Vec::<u8>::new());
        assert_eq!(DiscoveryPacket::default().encode(), Vec::<u8>::new());
        let info = DeviceInfo {
            port: -1,
            ..Default::default()
        };
        // tag 0x28 + 10 字节全 0xFF..0x01 varint。
        let bytes = info.encode();
        assert_eq!(bytes.len(), 11);
        assert_eq!(bytes[0], 0x28);
        assert_eq!(DeviceInfo::decode(&bytes).unwrap().port, -1);
    }

    #[test]
    fn packet_exact_wire_layout() {
        let packet = DiscoveryPacket {
            magic: MAGIC,
            device: Some(DeviceInfo {
                device_id: "a".into(),
                port: 1,
                protocol_version: "2".into(),
                ..Default::default()
            }),
            timestamp_ms: 1,
            cert_der: vec![0xAA],
            signature: vec![0xBB, 0xCC],
            unknown: Vec::new(),
        };
        let expected: Vec<u8> = vec![
            0x0D, 0x57, 0x41, 0x4C, 0x4C, // field1 fixed32 LE "WALL"
            0x12, 0x08, // field2 device, len 8
            0x0A, 0x01, b'a', // device_id
            0x28, 0x01, // port
            0x32, 0x01, b'2', // protocol_version
            0x18, 0x01, // field3 timestamp_ms
            0x22, 0x01, 0xAA, // field4 cert_der
            0x2A, 0x02, 0xBB, 0xCC, // field5 signature
        ];
        assert_eq!(packet.encode(), expected);
        assert_eq!(DiscoveryPacket::decode(&expected).unwrap(), packet);
    }

    #[test]
    fn unknown_fields_preserved_after_known() {
        // 未知字段 99 varint( tag varint 0x98 0x06,值 0x2A)放在
        // 已知字段之前;重编码时移到已知字段之后。
        let mut bytes = vec![0x98, 0x06, 0x2A];
        bytes.extend_from_slice(
            &DeviceInfo {
                device_id: "x".into(),
                ..Default::default()
            }
            .encode(),
        );
        let decoded = DeviceInfo::decode(&bytes).unwrap();
        assert_eq!(decoded.device_id, "x");
        assert_eq!(decoded.unknown, vec![0x98, 0x06, 0x2A]);
        let re = decoded.encode();
        assert_eq!(&re[..3], &[0x0A, 0x01, b'x']);
        assert_eq!(&re[3..], &[0x98, 0x06, 0x2A]);
        // 已知字段号但 wire type 不符(port 用 length-delimited)
        // 同样进 unknown。
        let wrong_wire = DeviceInfo::decode(&[0x2A, 0x01, 0x07]).unwrap();
        assert_eq!(wrong_wire.port, 0);
        assert_eq!(wrong_wire.unknown, vec![0x2A, 0x01, 0x07]);
    }

    #[test]
    fn duplicate_scalar_last_wins_and_device_merges() {
        // device 出现两次:第二次只带 port,不清掉第一次的 id。
        let first = DeviceInfo {
            device_id: "keep".into(),
            protocol_version: "2".into(),
            ..Default::default()
        };
        let second = DeviceInfo {
            port: 47520,
            ..Default::default()
        };
        let mut bytes = Vec::new();
        put_len_delim(&mut bytes, 2, &first.encode());
        put_len_delim(&mut bytes, 2, &second.encode());
        // timestamp 重复:last-wins。
        put_i64(&mut bytes, 3, 100);
        put_i64(&mut bytes, 3, 200);
        let packet = DiscoveryPacket::decode(&bytes).unwrap();
        let device = packet.device.unwrap();
        assert_eq!(device.device_id, "keep");
        assert_eq!(device.port, 47520);
        assert_eq!(packet.timestamp_ms, 200);
    }

    #[test]
    fn decode_rejects_malformed() {
        assert!(DiscoveryPacket::decode(&[0x0D, 0x01]).is_err()); // fixed32 截断
        assert!(DeviceInfo::decode(&[0x0A, 0x05, b'a']).is_err()); // 长度截断
        assert!(DeviceInfo::decode(&[0x0A, 0x01, 0xFF]).is_err()); // 非 UTF-8
        assert!(DeviceInfo::decode(&[0x00]).is_err()); // 字段号 0
        assert!(DeviceInfo::decode(&[0x0B]).is_err()); // wire type 3
        assert!(DeviceInfo::decode(&[0x28, 0x80]).is_err()); // varint 截断
    }

    #[test]
    fn announce_message_layout() {
        let msg = announce_message(0x0102_0304_0506_0708, &[0xAA, 0xBB]);
        assert_eq!(msg, vec![1, 2, 3, 4, 5, 6, 7, 8, 0xAA, 0xBB]);
    }

    #[test]
    fn announce_build_verify_and_tracker_accept() {
        let peer = peer_identity();
        let bytes = build_announce(&peer, 47520, 1_700_000_000_000).unwrap();
        let packet = DiscoveryPacket::decode(&bytes).unwrap();
        assert_eq!(packet.magic, MAGIC);
        let device = packet.device.as_ref().unwrap();
        // 精简披露:platform/model/cert_der 不进宣告 DeviceInfo。
        assert_eq!(device.platform, "");
        assert_eq!(device.device_model, "");
        assert!(device.cert_der.is_empty());
        assert_eq!(device.cert_fingerprint, peer.fingerprint);
        assert_eq!(packet.signature.len(), 64);
        assert_eq!(verify_announce(&packet, "me"), Ok(()));

        let mut tracker = DiscoveryTracker::new("me");
        tracker.note_started(1_700_000_000_000);
        match tracker.handle_datagram(&bytes, "192.168.1.5", 47521, 1_700_000_000_100) {
            DatagramOutcome::Accepted {
                device,
                is_new,
                address_changed,
                reply_due,
            } => {
                assert!(is_new);
                assert!(!address_changed);
                assert!(reply_due);
                assert_eq!(device.host, "192.168.1.5");
                assert_eq!(device.port, 47520);
                assert_eq!(device.last_seen_ms, 1_700_000_000_100);
            }
            other => panic!("expected accepted, got {other:?}"),
        }
        assert_eq!(tracker.current().len(), 1);
        assert_eq!(tracker.last_recv_any_ms(), 1_700_000_000_100);
    }

    #[test]
    fn tampered_and_self_and_bad_magic_rejected() {
        let peer = peer_identity();
        let mut tracker = DiscoveryTracker::new("me");
        // 篡改 device_name 同长度字节("Peer" -> "Qeer"):签名失效。
        let mut bytes = build_announce(&peer, 47520, 1_000_000).unwrap();
        let pos = bytes.windows(4).position(|w| w == b"Peer").unwrap();
        bytes[pos] = b'Q';
        assert_eq!(
            tracker.handle_datagram(&bytes, "10.0.0.2", 47521, 1_000_100),
            DatagramOutcome::Rejected(RejectReason::BadSignature)
        );
        // 自宣告。
        let me = test_identity("me", "Me", 2);
        let own = build_announce(&me, 47520, 1_000_000).unwrap();
        assert_eq!(
            tracker.handle_datagram(&own, "10.0.0.1", 47521, 1_000_100),
            DatagramOutcome::Rejected(RejectReason::SelfAnnouncement)
        );
        // magic 不符。
        let mut packet = build_announce_packet(&peer, 47520, 1_000_000).unwrap();
        packet.magic = 0xDEAD_BEEF;
        assert_eq!(
            tracker.handle_datagram(&packet.encode(), "10.0.0.2", 47521, 1_000_100),
            DatagramOutcome::Rejected(RejectReason::BadMagic)
        );
        // 指纹与证书不一致(签名本身对该 DeviceInfo 有效也拒)。
        let mut packet = build_announce_packet(&peer, 47520, 1_000_000).unwrap();
        packet.device.as_mut().unwrap().cert_fingerprint = "00".repeat(32);
        assert_eq!(
            tracker.handle_datagram(&packet.encode(), "10.0.0.2", 47521, 1_000_100),
            DatagramOutcome::Rejected(RejectReason::FingerprintMismatch)
        );
        assert!(tracker.current().is_empty());
        assert_eq!(tracker.last_recv_any_ms(), 0);
    }

    #[test]
    fn replay_rejected_refresh_and_address_change() {
        let peer = peer_identity();
        let mut tracker = DiscoveryTracker::new("me");
        let first = build_announce(&peer, 47520, 1_000_000).unwrap();
        assert!(matches!(
            tracker.handle_datagram(&first, "192.168.1.5", 47521, 1_000_000),
            DatagramOutcome::Accepted { is_new: true, .. }
        ));
        // 同一报文重复到达(组播+广播):重放丢弃,不刷新。
        assert_eq!(
            tracker.handle_datagram(&first, "192.168.1.5", 47521, 1_001_000),
            DatagramOutcome::Rejected(RejectReason::ReplayOrStaleTimestamp)
        );
        assert_eq!(tracker.get("peer-0001").unwrap().last_seen_ms, 1_000_000);
        // 更新时间戳 + 新地址/端口:刷新且标 address_changed;

        let second = build_announce(&peer, 47522, 1_003_000).unwrap();
        match tracker.handle_datagram(&second, "192.168.1.9", 47521, 1_003_000) {
            DatagramOutcome::Accepted {
                is_new,
                address_changed,
                reply_due,
                device,
            } => {
                assert!(!is_new);
                assert!(address_changed);
                assert!(reply_due); // 回执 key 含 host,新端点立即回执
                assert_eq!(device.host, "192.168.1.9");
                assert_eq!(device.port, 47522);
            }
            other => panic!("expected accepted, got {other:?}"),
        }
        // 回执限频:同 host:src_port 恰隔一个宣告间隔不回(严格大于才回)。
        let third = build_announce(&peer, 47522, 1_006_000).unwrap();
        match tracker.handle_datagram(&third, "192.168.1.9", 47521, 1_006_000) {
            DatagramOutcome::Accepted { reply_due, .. } => assert!(!reply_due),
            other => panic!("expected accepted, got {other:?}"),
        }
        // 换源端口则回(key 含源端口)。
        let fourth = build_announce(&peer, 47522, 1_006_001).unwrap();
        match tracker.handle_datagram(&fourth, "192.168.1.9", 40000, 1_006_001) {
            DatagramOutcome::Accepted { reply_due, .. } => assert!(reply_due),
            other => panic!("expected accepted, got {other:?}"),
        }
    }

    #[test]
    fn fingerprint_binding_until_expiry() {
        let peer = peer_identity();
        let impostor = test_identity("peer-0001", "Peer", 3);
        let mut tracker = DiscoveryTracker::new("me");
        let good = build_announce(&peer, 47520, 1_000_000).unwrap();
        assert!(matches!(
            tracker.handle_datagram(&good, "10.0.0.2", 47521, 1_000_000),
            DatagramOutcome::Accepted { .. }
        ));
        // 同 id 不同证书(签名自洽):绑定期内拒绝且不刷新。
        let fake = build_announce(&impostor, 47520, 1_001_000).unwrap();
        assert_eq!(
            tracker.handle_datagram(&fake, "10.0.0.3", 47521, 1_001_000),
            DatagramOutcome::Rejected(RejectReason::FingerprintChanged)
        );
        assert_eq!(tracker.get("peer-0001").unwrap().host, "10.0.0.2");
        // 过期后绑定与重放记录一并解除:新证书可重新 TOFU,
        // 且可用不大于旧最大值的时间戳。
        let expired = tracker.expire_stale(1_000_000 + 12_001);
        assert_eq!(expired, vec!["peer-0001".to_string()]);
        assert!(matches!(
            tracker.handle_datagram(&fake, "10.0.0.3", 47521, 1_012_002),
            DatagramOutcome::Accepted { is_new: true, .. }
        ));
    }

    #[test]
    fn expiry_boundary_strictly_greater_than_ttl() {
        let peer = peer_identity();
        let mut tracker = DiscoveryTracker::new("me"); // TTL = 3000*4
        let bytes = build_announce(&peer, 47520, 1_000_000).unwrap();
        assert!(matches!(
            tracker.handle_datagram(&bytes, "10.0.0.2", 47521, 1_000_000),
            DatagramOutcome::Accepted { .. }
        ));
        assert!(tracker.expire_stale(1_012_000).is_empty()); // 恰 TTL 不过期
        assert_eq!(tracker.current().len(), 1);
        assert_eq!(
            tracker.expire_stale(1_012_001),
            vec!["peer-0001".to_string()]
        );
        assert!(tracker.current().is_empty());
    }

    #[test]
    fn watchdog_semantics() {
        let mut tracker = DiscoveryTracker::new("me");
        assert!(!tracker.check_watchdog(1_000_000, true)); // 未启动
        tracker.note_started(1_000_000);
        assert!(!tracker.check_watchdog(1_090_000, true)); // 恰 90s 不触发
        assert!(!tracker.check_watchdog(1_090_001, false)); // 无配对设备不触发
        assert!(tracker.check_watchdog(1_090_001, true));
        assert!(!tracker.check_watchdog(1_090_002, true)); // 已打标不重复
        tracker.reset();
        assert_eq!(tracker.last_recv_any_ms(), 0);
    }

    #[test]
    fn scan_range_clamping() {
        // Dart 注释例:192.168.32.197/20 默认只扫本机所在 /22。
        assert_eq!(
            scan_range_for_address("192.168.32.197", 20),
            (addr_to_int("192.168.32.0"), 10)
        );
        // 纯单播上限 12:/20 全扫,基址仍对齐本机所在 /20。
        assert_eq!(
            scan_range_for_address_capped("192.168.32.197", 20, 12),
            (addr_to_int("192.168.32.0"), 12)
        );
        assert_eq!(
            scan_range_for_address("192.168.1.5", 24),
            (addr_to_int("192.168.1.0"), 8)
        );
        assert_eq!(
            scan_range_for_address("192.168.1.130", 25),
            (addr_to_int("192.168.1.128"), 7)
        );
        // /30、/31、/32 主机位钳制下限 2。
        for prefix in [30, 31, 32] {
            assert_eq!(
                scan_range_for_address("10.0.0.5", prefix),
                (addr_to_int("10.0.0.4"), 2),
                "prefix {prefix}"
            );
        }
        // 上限参数钳制 2..=12;超大网段按上限对齐本机所在块。
        assert_eq!(scan_range_for_address_capped("10.1.2.3", 8, 99).1, 12);
        assert_eq!(scan_range_for_address_capped("10.1.2.3", 8, 1).1, 2);
        assert_eq!(
            scan_range_for_address("10.1.2.3", 0),
            (addr_to_int("10.1.0.0"), 10)
        );
    }

    #[test]
    fn mask_and_addr_helpers() {
        assert_eq!(mask_to_prefix("255.255.255.0"), 24);
        assert_eq!(mask_to_prefix("255.255.240.0"), 20);
        assert_eq!(mask_to_prefix("0.0.0.0"), 0);
        // Dart 怪癖:高位零跳过、非连续掩码在首个 0 处停。
        assert_eq!(mask_to_prefix("0.0.0.255"), 8);
        assert_eq!(mask_to_prefix("255.0.255.0"), 8);
        assert_eq!(int_to_addr(addr_to_int("192.168.1.5")), "192.168.1.5");
        assert_eq!(addr_to_int("1.2.3"), 0);
        assert_eq!(addr_to_int("1.2.3.999"), 0);
    }

    #[test]
    fn scan_targets_exclude_network_and_broadcast() {
        let targets: Vec<u32> = scan_targets(addr_to_int("192.168.1.0"), 8).collect();
        assert_eq!(targets.len(), 254);
        assert_eq!(int_to_addr(targets[0]), "192.168.1.1");
        assert_eq!(int_to_addr(*targets.last().unwrap()), "192.168.1.254");
        let small: Vec<u32> = scan_targets(addr_to_int("10.0.0.4"), 2).collect();
        assert_eq!(
            small,
            vec![addr_to_int("10.0.0.5"), addr_to_int("10.0.0.6")]
        );
    }

    #[test]
    fn local_scan_ranges_mask_fallback_and_loopback() {
        let mut masks = HashMap::new();
        masks.insert("192.168.32.197".to_string(), "255.255.240.0".to_string());
        // 有真实掩码 /20:非单播钳 /22,单播全 /20。
        assert_eq!(
            local_scan_ranges(&["192.168.32.197"], &masks, false, false),
            vec![(addr_to_int("192.168.32.0"), 10)]
        );
        assert_eq!(
            local_scan_ranges(&["192.168.32.197"], &masks, true, false),
            vec![(addr_to_int("192.168.32.0"), 12)]
        );
        // 无掩码回退:非单播 /22,单播 /20。
        let empty = HashMap::new();
        assert_eq!(
            local_scan_ranges(&["192.168.32.197"], &empty, false, false),
            vec![(addr_to_int("192.168.32.0"), 10)]
        );
        assert_eq!(
            local_scan_ranges(&["192.168.32.197"], &empty, true, false),
            vec![(addr_to_int("192.168.32.0"), 12)]
        );
        // 掩码前缀 <8 视为不可用走回退;回环项在首且不钳制;
        // 同网段两地址去重。
        let mut bad = HashMap::new();
        bad.insert("10.0.0.5".to_string(), "0.0.0.0".to_string());
        assert_eq!(
            local_scan_ranges(&["10.0.0.5", "10.0.0.6"], &bad, false, true),
            vec![(addr_to_int("127.0.0.0"), 8), (addr_to_int("10.0.0.0"), 10)]
        );
    }

    #[test]
    fn broadcast_and_extra_target() {
        let mut masks = HashMap::new();
        masks.insert("192.168.32.197".to_string(), "255.255.240.0".to_string());
        assert_eq!(
            broadcast_addresses(&["192.168.32.197", "10.0.0.5"], &masks),
            vec![
                "192.168.47.255".to_string(),
                "10.0.0.255".to_string(),
                "255.255.255.255".to_string()
            ]
        );
        assert_eq!(
            parse_extra_target("192.168.1.5:47521", 47521),
            Some(("192.168.1.5".to_string(), 47521))
        );
        assert_eq!(
            parse_extra_target("192.168.1.5:abc", 47521),
            Some(("192.168.1.5".to_string(), 47521))
        );
        assert_eq!(parse_extra_target("192.168.1.5", 47521), None);
        assert_eq!(parse_extra_target(":47521", 47521), None);
    }
}
