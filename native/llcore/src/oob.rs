//! 带外(OOB)引导包:Base45 / LLB1·2·3 / LLT1 / QR 分片。
//!
//! 逐字节兼容 Dart 现版(金标冻结):
//! - LLB3. = Base45(LZMA-alone(JSON)),alone 头 0x5D + 字典 8MiB u32LE
//!   + 真实大小 u64LE,无 end marker;兼容解 LLB2 base64url(gzip)、
//!   LLB1 base64url 明文;JSON 键序与条件字段见 OobBlob::to_wire_json。
//! - LLT1. = base64url(JSON) 局域网载荷。
//! - Base45 RFC 9285,字母表含空格:输入只剥 \r\n\t,绝不 trim。
//! - QR LLQ3 分片默认 200 字符,首帧带 digest=SHA256(载荷)hex;
//!   兼容 LLQ2 解析。

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};
use crate::json::{self, Value};
use crate::util::{base64_decode, base64url_encode, hex_encode};

// ------------------------------------------------------------ Base45

const BASE45_ALPHABET: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

pub fn base45_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity((bytes.len() + 1) / 2 * 3);
    let mut chunks = bytes.chunks_exact(2);
    for pair in &mut chunks {
        let n = ((pair[0] as usize) << 8) | pair[1] as usize;
        s.push(BASE45_ALPHABET[n % 45] as char);
        s.push(BASE45_ALPHABET[(n / 45) % 45] as char);
        s.push(BASE45_ALPHABET[(n / 45 / 45) % 45] as char);
    }
    if let Some(&last) = chunks.remainder().first() {
        let n = last as usize;
        s.push(BASE45_ALPHABET[n % 45] as char);
        s.push(BASE45_ALPHABET[n / 45] as char);
    }
    s
}

fn base45_value(c: u8) -> Result<usize> {
    BASE45_ALPHABET
        .iter()
        .position(|&a| a == c)
        .ok_or(Error::Format("base45 invalid char"))
}

pub fn base45_decode(text: &str) -> Result<Vec<u8>> {
    let units = text.as_bytes();
    let mut out = Vec::with_capacity(units.len() / 3 * 2 + 2);
    let mut i = 0;
    while i + 2 < units.len() {
        let x = base45_value(units[i])?
            + base45_value(units[i + 1])? * 45
            + base45_value(units[i + 2])? * 45 * 45;
        if x > 65535 {
            return Err(Error::Format("base45 value out of range"));
        }
        out.push((x >> 8) as u8);
        out.push(x as u8);
        i += 3;
    }
    if i < units.len() {
        if i + 1 >= units.len() {
            return Err(Error::Format("base45 invalid length"));
        }
        let x = base45_value(units[i])? + base45_value(units[i + 1])? * 45;
        if x > 255 {
            return Err(Error::Format("base45 value out of range"));
        }
        out.push(x as u8);
    }
    Ok(out)
}

pub fn is_base45_charset(s: &str) -> bool {
    s.bytes().all(|c| BASE45_ALPHABET.contains(&c))
}

/// 只剥换行类空白(base45 字母表含空格,trim 会截断合法载荷)。
fn strip_crlf_tab(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\t'))
        .collect()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_fingerprint(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

// ------------------------------------------------------------ OOB blob

#[derive(Debug, Clone, PartialEq)]
pub struct OobBlob {
    pub blob_type: String, // "offer" | "answer"
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub fingerprint: String,
    pub device_model: String,
    pub cert_der: Vec<u8>,
    pub token: String,
    pub sdp: Option<String>,
    /// 候选 JSON 对象字符串(与 Dart 解码后口径一致)。
    pub candidates: Vec<String>,
    pub rendezvous_url: Option<String>,
    pub addresses: Vec<String>,
    pub created_at_ms: i64,
}

impl OobBlob {
    pub const TYPE_OFFER: &'static str = "offer";
    pub const TYPE_ANSWER: &'static str = "answer";

    /// 线上 JSON:键序与条件字段与 Dart encode() 逐项一致。
    pub fn to_wire_json(&self) -> Value {
        let compact_candidates: Vec<Value> = self
            .candidates
            .iter()
            .map(|c| match json::parse(c) {
                Ok(v @ Value::Object(_)) => Value::Array(vec![
                    v.get("candidate").cloned().unwrap_or(Value::str("")),
                    v.get("sdpMid").cloned().unwrap_or(Value::str("")),
                    v.get("sdpMLineIndex").cloned().unwrap_or(Value::int(0)),
                ]),
                _ => Value::Array(vec![Value::str(c.clone()), Value::str(""), Value::int(0)]),
            })
            .collect();
        let mut device = vec![
            ("id".into(), Value::str(self.device_id.clone())),
            ("name".into(), Value::str(self.device_name.clone())),
            ("platform".into(), Value::str(self.platform.clone())),
            ("fpr".into(), Value::str(self.fingerprint.clone())),
            ("model".into(), Value::str(self.device_model.clone())),
        ];
        if !self.cert_der.is_empty() {
            device.push(("crt".into(), Value::str(base64url_encode(&self.cert_der))));
        }
        let mut root = vec![
            ("v".into(), Value::int(1)),
            ("type".into(), Value::str(self.blob_type.clone())),
            ("device".into(), Value::Object(device)),
            ("token".into(), Value::str(self.token.clone())),
        ];
        if let Some(sdp) = &self.sdp {
            root.push((
                "rtc".into(),
                Value::Object(vec![
                    ("sdp".into(), Value::str(sdp.clone())),
                    ("candidates".into(), Value::Array(compact_candidates)),
                ]),
            ));
        }
        if let Some(rvu) = &self.rendezvous_url {
            if !rvu.is_empty() {
                root.push(("rvu".into(), Value::str(rvu.clone())));
            }
        }
        if !self.addresses.is_empty() {
            root.push((
                "addr".into(),
                Value::Array(
                    self.addresses
                        .iter()
                        .map(|a| Value::str(a.clone()))
                        .collect(),
                ),
            ));
        }
        root.push(("ts".into(), Value::int(self.created_at_ms)));
        Value::Object(root)
    }

    /// 编码为 LLB3.(Base45 + LZMA-alone)。
    pub fn encode(&self) -> Result<String> {
        let json_bytes = self.to_wire_json().to_json().into_bytes();
        let compressed = lzma_alone_compress(&json_bytes)?;
        Ok(format!("LLB3.{}", base45_encode(&compressed)))
    }

    pub fn decode(encoded: &str) -> Result<OobBlob> {
        Self::decode_at(encoded, now_ms())
    }

    /// 解码并校验(兼容 LLB3/LLB2/LLB1);now_ms 注入便于金标/测试
    /// (Dart 侧用系统时钟做未来时间窗口校验,口径相同)。
    pub fn decode_at(encoded: &str, now_ms: i64) -> Result<OobBlob> {
        let text = strip_crlf_tab(encoded);
        if text.len() > 256 * 1024 {
            return Err(Error::Format("oob blob too long"));
        }
        let json_bytes: Vec<u8> = if let Some(rest) = text.strip_prefix("LLB3.") {
            lzma_alone_decompress(&base45_decode(rest)?, 1024 * 1024)?
        } else if let Some(rest) = text.strip_prefix("LLB2.") {
            let gz = base64_decode(rest)?;
            gzip_decompress(&gz, 1024 * 1024)?
        } else if let Some(rest) = text.strip_prefix("LLB1.") {
            base64_decode(rest)?
        } else {
            return Err(Error::Format("not a LittleLaw oob blob (missing LLB prefix)"));
        };
        if json_bytes.len() > 1024 * 1024 {
            return Err(Error::Format("oob blob decompressed too long"));
        }
        let text = std::str::from_utf8(&json_bytes)
            .map_err(|_| Error::Format("oob blob is not UTF-8"))?;
        let root = json::parse(text)?;
        Self::from_wire_json(&root, now_ms)
    }

    pub fn from_wire_json(root: &Value, now_ms: i64) -> Result<OobBlob> {
        if root.get("v").and_then(|v| v.as_i64()) != Some(1) {
            return Err(Error::Format("oob blob version incompatible"));
        }
        let device = root
            .get("device")
            .filter(|d| d.is_object())
            .ok_or(Error::Format("oob blob missing device"))?;
        let blob_type = root
            .get("type")
            .and_then(|v| v.as_str())
            .filter(|t| *t == Self::TYPE_OFFER || *t == Self::TYPE_ANSWER)
            .ok_or(Error::Format("oob blob unknown type"))?
            .to_string();
        let ts = root
            .get("ts")
            .and_then(|v| v.as_i64())
            .filter(|ts| *ts > 0)
            .ok_or(Error::Format("oob blob missing timestamp"))?;
        // 时间戳双向窗口:明显未来 = 时钟回拨伪造(与 Dart 同界:1 天)。
        if now_ms - ts < -86_400_000 {
            return Err(Error::Format("oob blob timestamp in future"));
        }
        let fingerprint = device
            .get("fpr")
            .and_then(|v| v.as_str())
            .filter(|f| is_fingerprint(f))
            .ok_or(Error::Format("oob blob fingerprint missing/invalid"))?
            .to_string();
        let token = root
            .get("token")
            .and_then(|v| v.as_str())
            .filter(|t| !t.is_empty())
            .ok_or(Error::Format("oob blob missing token"))?
            .to_string();
        let cert_der = match device.get("crt").and_then(|v| v.as_str()) {
            Some(crt) if !crt.is_empty() => {
                base64_decode(crt).map_err(|_| Error::Format("oob blob cert field corrupt"))?
            }
            _ => Vec::new(),
        };
        let rtc = root.get("rtc").filter(|r| r.is_object());
        let addresses = match root.get("addr") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|a| {
                    a.as_str()
                        .map(|s| s.to_string())
                        .ok_or(Error::Format("oob blob addr not strings"))
                })
                .collect::<Result<Vec<_>>>()?,
            _ => Vec::new(),
        };
        let str_or = |v: Option<&Value>, default: &str| -> String {
            v.and_then(|x| x.as_str()).unwrap_or(default).to_string()
        };
        Ok(OobBlob {
            blob_type,
            device_id: str_or(device.get("id"), ""),
            device_name: str_or(device.get("name"), "未知设备"),
            platform: str_or(device.get("platform"), "unknown"),
            fingerprint,
            device_model: str_or(device.get("model"), ""),
            cert_der,
            token,
            sdp: rtc
                .and_then(|r| r.get("sdp"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            candidates: decode_candidates(rtc.and_then(|r| r.get("candidates"))),
            rendezvous_url: root
                .get("rvu")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            addresses,
            created_at_ms: ts,
        })
    }

    /// FFI/上层用的结构化 JSON(字段名展开,candidates 为 JSON 字符串)。
    pub fn to_api_json(&self) -> Value {
        Value::Object(vec![
            ("type".into(), Value::str(self.blob_type.clone())),
            ("deviceId".into(), Value::str(self.device_id.clone())),
            ("deviceName".into(), Value::str(self.device_name.clone())),
            ("platform".into(), Value::str(self.platform.clone())),
            ("fingerprint".into(), Value::str(self.fingerprint.clone())),
            ("deviceModel".into(), Value::str(self.device_model.clone())),
            (
                "certDer".into(),
                Value::str(base64url_encode(&self.cert_der)),
            ),
            ("token".into(), Value::str(self.token.clone())),
            (
                "sdp".into(),
                self.sdp.clone().map(Value::str).unwrap_or(Value::Null),
            ),
            (
                "candidates".into(),
                Value::Array(
                    self.candidates
                        .iter()
                        .map(|c| Value::str(c.clone()))
                        .collect(),
                ),
            ),
            (
                "rendezvousUrl".into(),
                self.rendezvous_url
                    .clone()
                    .map(Value::str)
                    .unwrap_or(Value::Null),
            ),
            (
                "addresses".into(),
                Value::Array(
                    self.addresses
                        .iter()
                        .map(|a| Value::str(a.clone()))
                        .collect(),
                ),
            ),
            ("createdAtMs".into(), Value::int(self.created_at_ms)),
        ])
    }

    pub fn from_api_json(v: &Value) -> Result<OobBlob> {
        let req = |key: &str| -> Result<String> {
            v.get(key)
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .ok_or(Error::Arg("oob api json missing string field"))
        };
        let opt = |key: &str| -> Option<String> {
            v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
        };
        let str_list = |key: &str| -> Vec<String> {
            v.get(key)
                .and_then(|x| x.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|a| a.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(OobBlob {
            blob_type: req("type")?,
            device_id: req("deviceId")?,
            device_name: req("deviceName")?,
            platform: req("platform")?,
            fingerprint: req("fingerprint")?,
            device_model: opt("deviceModel").unwrap_or_default(),
            cert_der: match opt("certDer") {
                Some(b64) if !b64.is_empty() => base64_decode(&b64)?,
                _ => Vec::new(),
            },
            token: req("token")?,
            sdp: opt("sdp"),
            candidates: str_list("candidates"),
            rendezvous_url: opt("rendezvousUrl"),
            addresses: str_list("addresses"),
            created_at_ms: v
                .get("createdAtMs")
                .and_then(|x| x.as_i64())
                .unwrap_or_else(now_ms),
        })
    }
}

/// 候选解码:紧凑数组 [c,mid,idx] 与旧 JSON 字符串统一为 JSON 对象字符串。
fn decode_candidates(raw: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = raw else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|e| match e {
            Value::Str(s) => Some(s.clone()),
            Value::Array(parts) => Some(
                Value::Object(vec![
                    (
                        "candidate".into(),
                        parts.first().cloned().unwrap_or(Value::str("")),
                    ),
                    (
                        "sdpMid".into(),
                        parts.get(1).cloned().unwrap_or(Value::str("")),
                    ),
                    (
                        "sdpMLineIndex".into(),
                        parts.get(2).cloned().unwrap_or(Value::int(0)),
                    ),
                ])
                .to_json(),
            ),
            _ => Some(String::new()),
        })
        .filter(|s| !s.is_empty())
        .collect()
}

// ------------------------------------------------------------ LZMA / gzip

/// LZMA-alone 压缩:lzma-rs 默认 props 0x5D(lc3/lp0/pb2)、字典 8MiB,
/// 写入真实大小且不写 end marker —— 与 Dart lzma 包同头形态。
/// (编码器为字面量实现,产物略大但格式合法,Dart 侧可解。)
pub fn lzma_alone_compress(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let options = lzma_rs::compress::Options {
        unpacked_size: lzma_rs::compress::UnpackedSize::WriteToHeader(Some(data.len() as u64)),
    };
    let mut input = std::io::Cursor::new(data);
    lzma_rs::lzma_compress_with_options(&mut input, &mut out, &options)
        .map_err(|e| Error::Io(e.to_string()))?;
    Ok(out)
}

struct LimitedWriter {
    buf: Vec<u8>,
    limit: usize,
}

impl Write for LimitedWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.buf.len() + data.len() > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "decompressed size over limit",
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn lzma_alone_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut input = std::io::BufReader::new(std::io::Cursor::new(data));
    let mut writer = LimitedWriter {
        buf: Vec::new(),
        limit,
    };
    lzma_rs::lzma_decompress(&mut input, &mut writer)
        .map_err(|_| Error::Format("lzma decompress failed"))?;
    Ok(writer.buf)
}

pub fn gzip_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut decoder = flate2::read::GzDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| Error::Format("gzip decompress failed"))?;
    if out.len() > limit {
        return Err(Error::Format("gzip decompressed too long"));
    }
    Ok(out)
}

// ------------------------------------------------------------ LAN OOB

#[derive(Debug, Clone, PartialEq)]
pub struct LanOobPayload {
    pub tap_token: String,
    pub addresses: Vec<String>,
    pub device_id: String,
    pub device_name: String,
    pub fingerprint: String,
    pub created_at_ms: i64,
}

impl LanOobPayload {
    /// LLT1. + base64url(JSON),键序 v/tap/addr/id/name/fpr/ts。
    pub fn encode(&self) -> String {
        let json = Value::Object(vec![
            ("v".into(), Value::int(1)),
            ("tap".into(), Value::str(self.tap_token.clone())),
            (
                "addr".into(),
                Value::Array(
                    self.addresses
                        .iter()
                        .map(|a| Value::str(a.clone()))
                        .collect(),
                ),
            ),
            ("id".into(), Value::str(self.device_id.clone())),
            ("name".into(), Value::str(self.device_name.clone())),
            ("fpr".into(), Value::str(self.fingerprint.clone())),
            ("ts".into(), Value::int(self.created_at_ms)),
        ])
        .to_json();
        format!("LLT1.{}", base64url_encode(json.as_bytes()))
    }

    pub fn decode(encoded: &str) -> Result<LanOobPayload> {
        let text = strip_crlf_tab(encoded);
        let rest = text.strip_prefix("LLT1.").ok_or(Error::Format(
            "not a LittleLaw LAN payload (missing LLT1 prefix)",
        ))?;
        let bytes = base64_decode(rest).map_err(|_| Error::Format("LAN payload corrupt"))?;
        let text = std::str::from_utf8(&bytes).map_err(|_| Error::Format("LAN payload corrupt"))?;
        let root = json::parse(text).map_err(|_| Error::Format("LAN payload corrupt"))?;
        if root.get("v").and_then(|v| v.as_i64()) != Some(1) {
            return Err(Error::Format("LAN payload version incompatible"));
        }
        let tap = root
            .get("tap")
            .and_then(|v| v.as_str())
            .filter(|t| !t.is_empty())
            .ok_or(Error::Format("LAN payload missing token/address"))?
            .to_string();
        let addresses: Vec<String> = match root.get("addr").and_then(|v| v.as_array()) {
            Some(items) => items
                .iter()
                .map(|a| a.as_str().map(|s| s.to_string()))
                .collect::<Option<Vec<_>>>()
                .ok_or(Error::Format("LAN payload missing token/address"))?,
            None => return Err(Error::Format("LAN payload missing token/address")),
        };
        if addresses.is_empty() {
            return Err(Error::Format("LAN payload missing token/address"));
        }
        let fingerprint = root
            .get("fpr")
            .and_then(|v| v.as_str())
            .filter(|f| is_fingerprint(f))
            .ok_or(Error::Format("LAN payload missing valid fingerprint"))?
            .to_string();
        Ok(LanOobPayload {
            tap_token: tap,
            addresses,
            device_id: root
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            device_name: root
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            fingerprint,
            created_at_ms: root.get("ts").and_then(|v| v.as_i64()).unwrap_or(0),
        })
    }

    pub fn to_api_json(&self) -> Value {
        Value::Object(vec![
            ("tapToken".into(), Value::str(self.tap_token.clone())),
            (
                "addresses".into(),
                Value::Array(
                    self.addresses
                        .iter()
                        .map(|a| Value::str(a.clone()))
                        .collect(),
                ),
            ),
            ("deviceId".into(), Value::str(self.device_id.clone())),
            ("deviceName".into(), Value::str(self.device_name.clone())),
            ("fingerprint".into(), Value::str(self.fingerprint.clone())),
            ("createdAtMs".into(), Value::int(self.created_at_ms)),
        ])
    }

    pub fn from_api_json(v: &Value) -> Result<LanOobPayload> {
        let req = |key: &str| -> Result<String> {
            v.get(key)
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .ok_or(Error::Arg("lan api json missing string field"))
        };
        Ok(LanOobPayload {
            tap_token: req("tapToken")?,
            addresses: v
                .get("addresses")
                .and_then(|x| x.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|a| a.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default(),
            device_id: req("deviceId")?,
            device_name: req("deviceName")?,
            fingerprint: req("fingerprint")?,
            created_at_ms: v
                .get("createdAtMs")
                .and_then(|x| x.as_i64())
                .unwrap_or_else(now_ms),
        })
    }
}

// ------------------------------------------------------------ 配对码分类

/// 扫码配对码种类:扫码端据此自动分流,不靠用户选。
/// - Lan:LLT1. 局域网码(IP:端口+指纹+一次性 tap 令牌),
///   直连对方 gRPC PairWithTap,不经中转;
/// - Remote:LLB1/2/3. 远程引导包(offer/answer),经中转
///   或应答码回传。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairCodeKind {
    Lan,
    Remote,
}

impl PairCodeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            PairCodeKind::Lan => "lan",
            PairCodeKind::Remote => "remote",
        }
    }
}

/// 按前缀识别配对码(只剥换行类空白,口径同各 decode)。
/// LLQ 分片帧须先重组再分类,这里返回 None。
pub fn classify_pair_code(text: &str) -> Option<PairCodeKind> {
    let t = strip_crlf_tab(text);
    if t.starts_with("LLT1.") {
        Some(PairCodeKind::Lan)
    } else if t.starts_with("LLB3.") || t.starts_with("LLB2.") || t.starts_with("LLB1.") {
        Some(PairCodeKind::Remote)
    } else {
        None
    }
}

/// 解析局域网码地址候选 "host:port"(IPv6 写 "[::1]:47520")。
/// host 非空且不含空白,port 1..=65535;不合规返回 None,
/// 调用方跳过该候选而不是整码失败(与 Dart useFirstReachable 同)。
pub fn parse_lan_address(address: &str) -> Option<(String, u16)> {
    let address = address.trim();
    let (host, port_text) = if let Some(rest) = address.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        (host, tail.strip_prefix(':')?)
    } else {
        let (host, port) = address.rsplit_once(':')?;
        (host, port)
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    let port: u32 = port_text.parse().ok()?;
    if port == 0 || port > 65535 {
        return None;
    }
    Some((host.to_string(), port as u16))
}

impl LanOobPayload {
    /// 有效地址候选(解析+去重,保持码内顺序)。
    pub fn endpoints(&self) -> Vec<(String, u16)> {
        let mut out: Vec<(String, u16)> = Vec::new();
        for address in &self.addresses {
            if let Some(endpoint) = parse_lan_address(address) {
                if !out.contains(&endpoint) {
                    out.push(endpoint);
                }
            }
        }
        out
    }
}

// ------------------------------------------------------------ QR 分片

pub const QR_DEFAULT_CHUNK_SIZE: usize = 200;

/// 切分 LLQ3 帧:LLQ3.<batch>.<total>.<seq>.[<digest>.]<chunk>,
/// digest 仅首帧,= SHA256(载荷 UTF-8) hex。batch 缺省随机 6 位 hex。
/// 按字符切分(载荷为 base45 ASCII 时与 Dart codeUnits 切分一致)。
pub fn qr_split(payload: &str, chunk_size: usize, batch: Option<&str>) -> Result<Vec<String>> {
    if chunk_size == 0 {
        return Err(Error::Arg("chunk size must be positive"));
    }
    if payload.is_empty() {
        return Ok(Vec::new());
    }
    let digest = hex_encode(&llcrypto::sha256(payload.as_bytes()));
    let chars: Vec<char> = payload.chars().collect();
    let chunks: Vec<String> = chars
        .chunks(chunk_size)
        .map(|c| c.iter().collect::<String>())
        .collect();
    let total = chunks.len();
    let batch = match batch {
        Some(b) => b.to_string(),
        None => {
            let mut rnd = [0u8; 3];
            if !llcrypto::random_bytes(&mut rnd) {
                return Err(Error::Io("random source failed".into()));
            }
            hex_encode(&rnd)
        }
    };
    Ok(chunks
        .into_iter()
        .enumerate()
        .map(|(seq, chunk)| {
            if seq == 0 {
                format!("LLQ3.{batch}.{total}.1.{digest}.{chunk}")
            } else {
                format!("LLQ3.{batch}.{total}.{}.{chunk}", seq + 1)
            }
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq)]
pub struct QrFrame {
    pub total: usize,
    pub seq: usize,
    pub payload: String,
    pub batch: Option<String>,
    pub digest: Option<String>,
}

pub fn qr_is_chunk(text: &str) -> bool {
    let t = strip_crlf_tab(text);
    t.starts_with("LLQ3.") || t.starts_with("LLQ2.")
}

/// 解析帧头(兼容 LLQ3/LLQ2);非分片帧返回 None。
pub fn qr_parse_frame(text: &str) -> Option<QrFrame> {
    let t = strip_crlf_tab(text);
    if let Some(rest) = t.strip_prefix("LLQ3.") {
        let mut parts = rest.splitn(4, '.');
        let batch = parts.next()?;
        let total: usize = parts.next()?.parse().ok()?;
        let seq: usize = parts.next()?.parse().ok()?;
        let mut payload = parts.next()?;
        if batch.is_empty() || total == 0 || seq == 0 || seq > total {
            return None;
        }
        let mut digest = None;
        if seq == 1 && payload.len() > 65 {
            let (head, tail) = payload.split_at(64);
            if is_fingerprint(head) && tail.starts_with('.') {
                digest = Some(head.to_string());
                payload = &tail[1..];
            }
        }
        return Some(QrFrame {
            total,
            seq,
            payload: payload.to_string(),
            batch: Some(batch.to_string()),
            digest,
        });
    }
    if let Some(rest) = t.strip_prefix("LLQ2.") {
        let mut parts = rest.splitn(3, '.');
        let total: usize = parts.next()?.parse().ok()?;
        let seq: usize = parts.next()?.parse().ok()?;
        let payload = parts.next()?;
        if total == 0 || seq == 0 || seq > total {
            return None;
        }
        return Some(QrFrame {
            total,
            seq,
            payload: payload.to_string(),
            batch: None,
            digest: None,
        });
    }
    None
}

/// 重组器:顺序无关、可去重;按 batch 分流,同 seq 不同内容重置;
/// 齐套后 SHA-256 终检,不匹配产出 None 并自动重置(与 Dart 同语义)。
#[derive(Default)]
pub struct QrReassembler {
    batch: Option<Option<String>>,
    total: Option<usize>,
    digest: Option<String>,
    parts: BTreeMap<usize, String>,
}

impl QrReassembler {
    pub fn new() -> QrReassembler {
        QrReassembler::default()
    }
    pub fn total(&self) -> usize {
        self.total.unwrap_or(0)
    }
    pub fn received(&self) -> usize {
        self.parts.len()
    }
    pub fn complete(&self) -> bool {
        self.total.map(|t| self.parts.len() == t).unwrap_or(false)
    }

    /// 喂入一帧,返回是否为新有效帧。
    pub fn add(&mut self, frame_text: &str) -> bool {
        let Some(frame) = qr_parse_frame(frame_text) else {
            return false;
        };
        if self.batch.as_ref() != Some(&frame.batch) || self.total != Some(frame.total) {
            self.batch = Some(frame.batch.clone());
            self.total = Some(frame.total);
            self.digest = frame.digest.clone();
            self.parts.clear();
        }
        if self.digest.is_none() {
            self.digest = frame.digest.clone();
        }
        if let Some(existing) = self.parts.get(&frame.seq) {
            if *existing == frame.payload {
                return false;
            }
            self.parts.clear();
            self.digest = frame.digest.clone();
        }
        self.parts.insert(frame.seq, frame.payload);
        true
    }

    pub fn payload(&mut self) -> Option<String> {
        if !self.complete() {
            return None;
        }
        let total = self.total.unwrap();
        let mut joined = String::new();
        for seq in 1..=total {
            joined.push_str(self.parts.get(&seq)?);
        }
        if let Some(digest) = &self.digest {
            if hex_encode(&llcrypto::sha256(joined.as_bytes())) != *digest {
                self.reset();
                return None;
            }
        }
        Some(joined)
    }

    pub fn reset(&mut self) {
        self.batch = None;
        self.total = None;
        self.digest = None;
        self.parts.clear();
    }
}
