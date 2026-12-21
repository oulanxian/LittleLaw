//! Envelope 及 payload 消息的 protobuf 编解码(手写 varint /
//! length-delimited,无依赖),与 Dart protobuf 生成代码逐字节兼容。
//!
//! 兼容规则(对齐 proto3 + Dart 生成代码行为):
//! - 编码字段按字段号升序,proto3 默认值省略;但 Dart 生成代码对
//!   显式赋值的默认字段写出存在性(如 kind=0 写 28 00),故每消息带
//!   present 位掩码(bit=字段号):解码记录、编码时 present 的默认
//!   字段照写,保证 Dart 字节解码→重编码逐字节一致。repeated
//!   string 逐条编码,空串条目照常写出。
//! - 负 int32 先符号扩展到 64 位,与负 int64 一样写 10 字节 varint;
//!   解码 int32/uint32 截断低 32 位,bool 非零即 true。
//! - oneof 子消息即使全为默认值也编码为空子消息(tag + 长度 0),
//!   以保留 oneof 的存在性。
//! - 未知字段(含已知字段号但 wire type 不符者)保留原始字节
//!   (tag + 值,原样),重编码时附在全部已知字段之后,与 Dart
//!   unknownFields 的写出位置一致。
//! - 奇异字段重复出现 last-wins;oneof 重复出现整体替换(last-wins,
//!   不做子消息合并)。
//! - 字符串做 UTF-8 校验;截断、varint 溢出(超过 10 字节或第 10
//!   字节超出 64 位)、非法 wire type(3/4/6/7)、字段号 0 或超出
//!   protobuf 上限,均报 Error::Format。
//!
//! 字段号严格按 proto/littlelaw.proto 的 Envelope oneof 及其子消息;
//! DeviceInfo / 配对 / 文件传输等非 Envelope 消息不在本模块范围。

use crate::error::{Error, Result};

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

/// 无条件写 length-delimited 字段(repeated 条目、oneof 子消息用)。
fn put_len_delim(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_tag(out, field, 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_i64(out: &mut Vec<u8>, field: u32, v: i64, force: bool) {
    if v != 0 || force {
        put_tag(out, field, 0);
        put_varint(out, v as u64);
    }
}

fn put_i32(out: &mut Vec<u8>, field: u32, v: i32, force: bool) {
    if v != 0 || force {
        put_tag(out, field, 0);
        // 符号扩展到 64 位:负数写满 10 字节,与 Dart 一致。
        put_varint(out, v as i64 as u64);
    }
}

fn put_u32(out: &mut Vec<u8>, field: u32, v: u32, force: bool) {
    if v != 0 || force {
        put_tag(out, field, 0);
        put_varint(out, v as u64);
    }
}

fn put_bool(out: &mut Vec<u8>, field: u32, v: bool, force: bool) {
    if v || force {
        put_tag(out, field, 0);
        // 显式存在(force)的 false 必须写 0:曾恒写 1,
        // ChatDeleted.clear_all=false 被对端解成 true,
        // 删单条变整会话清空(iOS 删一条 Mac 全清)。
        out.push(v as u8);
    }
}

fn put_str(out: &mut Vec<u8>, field: u32, v: &str, force: bool) {
    if !v.is_empty() || force {
        put_len_delim(out, field, v.as_bytes());
    }
}

fn put_bytes(out: &mut Vec<u8>, field: u32, v: &[u8], force: bool) {
    if !v.is_empty() || force {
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

// ------------------------------------------------------------ payload 消息

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hello {
    pub applied_peer_seq: i64,
    pub epoch: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl Hello {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i64(
            &mut out,
            1,
            self.applied_peer_seq,
            self.present >> 1 & 1 == 1,
        );
        put_i64(&mut out, 2, self.epoch, self.present >> 2 & 1 == 1);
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
                (1, 0) => {
                    msg.present |= 1u64 << 1;
                    msg.applied_peer_seq = r.read_varint()? as i64
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.epoch = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChatMessage {
    pub msg_id: String,
    pub op_seq: i64,
    pub lamport: i64,
    pub created_at_ms: i64,
    pub kind: i32,
    pub text: String,
    pub file_id: String,
    pub file_name: String,
    pub file_size: i64,
    pub file_sha256: String,
    pub conv_peer: String,
    pub sender: String,
    pub group_id: String,
    pub duration_ms: i32,
    pub read: bool,
    pub entities: String,
    pub expire_after_sec: i32,
    pub album_id: String,
    pub spoiler: bool,
    pub edited: bool,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl ChatMessage {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.msg_id, self.present >> 1 & 1 == 1);
        put_i64(&mut out, 2, self.op_seq, self.present >> 2 & 1 == 1);
        put_i64(&mut out, 3, self.lamport, self.present >> 3 & 1 == 1);
        put_i64(&mut out, 4, self.created_at_ms, self.present >> 4 & 1 == 1);
        put_i32(&mut out, 5, self.kind, self.present >> 5 & 1 == 1);
        put_str(&mut out, 6, &self.text, self.present >> 6 & 1 == 1);
        put_str(&mut out, 7, &self.file_id, self.present >> 7 & 1 == 1);
        put_str(&mut out, 8, &self.file_name, self.present >> 8 & 1 == 1);
        put_i64(&mut out, 9, self.file_size, self.present >> 9 & 1 == 1);
        put_str(&mut out, 10, &self.file_sha256, self.present >> 10 & 1 == 1);
        put_str(&mut out, 11, &self.conv_peer, self.present >> 11 & 1 == 1);
        put_str(&mut out, 12, &self.sender, self.present >> 12 & 1 == 1);
        put_str(&mut out, 13, &self.group_id, self.present >> 13 & 1 == 1);
        put_i32(&mut out, 14, self.duration_ms, self.present >> 14 & 1 == 1);
        put_bool(&mut out, 15, self.read, self.present >> 15 & 1 == 1);
        put_str(&mut out, 16, &self.entities, self.present >> 16 & 1 == 1);
        put_i32(
            &mut out,
            17,
            self.expire_after_sec,
            self.present >> 17 & 1 == 1,
        );
        put_str(&mut out, 18, &self.album_id, self.present >> 18 & 1 == 1);
        put_bool(&mut out, 19, self.spoiler, self.present >> 19 & 1 == 1);
        put_bool(&mut out, 20, self.edited, self.present >> 20 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.msg_id = r.read_string()?
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.op_seq = r.read_varint()? as i64
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.lamport = r.read_varint()? as i64
                }
                (4, 0) => {
                    msg.present |= 1u64 << 4;
                    msg.created_at_ms = r.read_varint()? as i64
                }
                (5, 0) => {
                    msg.present |= 1u64 << 5;
                    msg.kind = r.read_varint()? as i32
                }
                (6, 2) => {
                    msg.present |= 1u64 << 6;
                    msg.text = r.read_string()?
                }
                (7, 2) => {
                    msg.present |= 1u64 << 7;
                    msg.file_id = r.read_string()?
                }
                (8, 2) => {
                    msg.present |= 1u64 << 8;
                    msg.file_name = r.read_string()?
                }
                (9, 0) => {
                    msg.present |= 1u64 << 9;
                    msg.file_size = r.read_varint()? as i64
                }
                (10, 2) => {
                    msg.present |= 1u64 << 10;
                    msg.file_sha256 = r.read_string()?
                }
                (11, 2) => {
                    msg.present |= 1u64 << 11;
                    msg.conv_peer = r.read_string()?
                }
                (12, 2) => {
                    msg.present |= 1u64 << 12;
                    msg.sender = r.read_string()?
                }
                (13, 2) => {
                    msg.present |= 1u64 << 13;
                    msg.group_id = r.read_string()?
                }
                (14, 0) => {
                    msg.present |= 1u64 << 14;
                    msg.duration_ms = r.read_varint()? as i32
                }
                (15, 0) => {
                    msg.present |= 1u64 << 15;
                    msg.read = r.read_varint()? != 0
                }
                (16, 2) => {
                    msg.present |= 1u64 << 16;
                    msg.entities = r.read_string()?
                }
                (17, 0) => {
                    msg.present |= 1u64 << 17;
                    msg.expire_after_sec = r.read_varint()? as i32
                }
                (18, 2) => {
                    msg.present |= 1u64 << 18;
                    msg.album_id = r.read_string()?
                }
                (19, 0) => {
                    msg.present |= 1u64 << 19;
                    msg.spoiler = r.read_varint()? != 0
                }
                (20, 0) => {
                    msg.present |= 1u64 << 20;
                    msg.edited = r.read_varint()? != 0
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChatDeleted {
    pub op_seq: i64,
    pub msg_ids: Vec<String>,
    pub clear_all: bool,
    pub conv_peer: String,
    pub group_id: String,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl ChatDeleted {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i64(&mut out, 1, self.op_seq, self.present >> 1 & 1 == 1);
        for v in &self.msg_ids {
            put_len_delim(&mut out, 2, v.as_bytes());
        }
        put_bool(&mut out, 3, self.clear_all, self.present >> 3 & 1 == 1);
        put_str(&mut out, 4, &self.conv_peer, self.present >> 4 & 1 == 1);
        put_str(&mut out, 5, &self.group_id, self.present >> 5 & 1 == 1);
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
                (1, 0) => {
                    msg.present |= 1u64 << 1;
                    msg.op_seq = r.read_varint()? as i64
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.msg_ids.push(r.read_string()?)
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.clear_all = r.read_varint()? != 0
                }
                (4, 2) => {
                    msg.present |= 1u64 << 4;
                    msg.conv_peer = r.read_string()?
                }
                (5, 2) => {
                    msg.present |= 1u64 << 5;
                    msg.group_id = r.read_string()?
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupSync {
    pub group_id: String,
    pub name: String,
    pub member_ids: Vec<String>,
    pub created_at_ms: i64,
    pub dissolved: bool,
    pub avatar_png: Vec<u8>,
    pub op_seq: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl GroupSync {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.group_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.name, self.present >> 2 & 1 == 1);
        for v in &self.member_ids {
            put_len_delim(&mut out, 3, v.as_bytes());
        }
        put_i64(&mut out, 4, self.created_at_ms, self.present >> 4 & 1 == 1);
        put_bool(&mut out, 5, self.dissolved, self.present >> 5 & 1 == 1);
        put_bytes(&mut out, 6, &self.avatar_png, self.present >> 6 & 1 == 1);
        put_i64(&mut out, 7, self.op_seq, self.present >> 7 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.group_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.name = r.read_string()?
                }
                (3, 2) => {
                    msg.present |= 1u64 << 3;
                    msg.member_ids.push(r.read_string()?)
                }
                (4, 0) => {
                    msg.present |= 1u64 << 4;
                    msg.created_at_ms = r.read_varint()? as i64
                }
                (5, 0) => {
                    msg.present |= 1u64 << 5;
                    msg.dissolved = r.read_varint()? != 0
                }
                (6, 2) => {
                    msg.present |= 1u64 << 6;
                    msg.avatar_png = r.read_bytes()?.to_vec()
                }
                (7, 0) => {
                    msg.present |= 1u64 << 7;
                    msg.op_seq = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadReceipt {
    pub reader: String,
    pub conv_peer: String,
    pub group_id: String,
    pub msg_ids: Vec<String>,
    pub op_seq: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl ReadReceipt {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.reader, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.conv_peer, self.present >> 2 & 1 == 1);
        put_str(&mut out, 3, &self.group_id, self.present >> 3 & 1 == 1);
        for v in &self.msg_ids {
            put_len_delim(&mut out, 4, v.as_bytes());
        }
        put_i64(&mut out, 5, self.op_seq, self.present >> 5 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.reader = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.conv_peer = r.read_string()?
                }
                (3, 2) => {
                    msg.present |= 1u64 << 3;
                    msg.group_id = r.read_string()?
                }
                (4, 2) => {
                    msg.present |= 1u64 << 4;
                    msg.msg_ids.push(r.read_string()?)
                }
                (5, 0) => {
                    msg.present |= 1u64 << 5;
                    msg.op_seq = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReactionUpdate {
    pub msg_id: String,
    pub group_id: String,
    pub conv_peer: String,
    pub device_id: String,
    pub emoji: String,
    pub op_seq: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl ReactionUpdate {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.msg_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.group_id, self.present >> 2 & 1 == 1);
        put_str(&mut out, 3, &self.conv_peer, self.present >> 3 & 1 == 1);
        put_str(&mut out, 4, &self.device_id, self.present >> 4 & 1 == 1);
        put_str(&mut out, 5, &self.emoji, self.present >> 5 & 1 == 1);
        put_i64(&mut out, 6, self.op_seq, self.present >> 6 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.msg_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.group_id = r.read_string()?
                }
                (3, 2) => {
                    msg.present |= 1u64 << 3;
                    msg.conv_peer = r.read_string()?
                }
                (4, 2) => {
                    msg.present |= 1u64 << 4;
                    msg.device_id = r.read_string()?
                }
                (5, 2) => {
                    msg.present |= 1u64 << 5;
                    msg.emoji = r.read_string()?
                }
                (6, 0) => {
                    msg.present |= 1u64 << 6;
                    msg.op_seq = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProfileUpdate {
    pub device_name: String,
    pub avatar_png: Vec<u8>,
    pub op_seq: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl ProfileUpdate {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.device_name, self.present >> 1 & 1 == 1);
        put_bytes(&mut out, 2, &self.avatar_png, self.present >> 2 & 1 == 1);
        put_i64(&mut out, 3, self.op_seq, self.present >> 3 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.device_name = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.avatar_png = r.read_bytes()?.to_vec()
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.op_seq = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Noop {
    pub op_seq: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl Noop {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i64(&mut out, 1, self.op_seq, self.present >> 1 & 1 == 1);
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
                (1, 0) => {
                    msg.present |= 1u64 << 1;
                    msg.op_seq = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncAck {
    pub envelope_ids: Vec<String>,
    pub applied_peer_seq: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl SyncAck {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for v in &self.envelope_ids {
            put_len_delim(&mut out, 1, v.as_bytes());
        }
        put_i64(
            &mut out,
            2,
            self.applied_peer_seq,
            self.present >> 2 & 1 == 1,
        );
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.envelope_ids.push(r.read_string()?)
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.applied_peer_seq = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClipboardSync {
    pub text: String,
    pub at_ms: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl ClipboardSync {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.text, self.present >> 1 & 1 == 1);
        put_i64(&mut out, 2, self.at_ms, self.present >> 2 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.text = r.read_string()?
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.at_ms = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Heartbeat {
    pub at_ms: i64,
    pub reply: bool,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl Heartbeat {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i64(&mut out, 1, self.at_ms, self.present >> 1 & 1 == 1);
        put_bool(&mut out, 2, self.reply, self.present >> 2 & 1 == 1);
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
                (1, 0) => {
                    msg.present |= 1u64 << 1;
                    msg.at_ms = r.read_varint()? as i64
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.reply = r.read_varint()? != 0
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileCancel {
    pub file_id: String,
    pub reason: String,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl FileCancel {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.file_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.reason, self.present >> 2 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.file_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.reason = r.read_string()?
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnpairNotice {
    pub device_id: String,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl UnpairNotice {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.device_id, self.present >> 1 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.device_id = r.read_string()?
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

/// 直连信令载体(Envelope 字段 25,原生内核扩展):已认证
/// 活链路(局域网/P2P gRPC)上承载与中转 signal 同形状的
/// JSON 载荷({kind:"remote",messageBase64} 等),使远控等
/// 信令在无中转/中转未连时也能经直连到达。旧端不识字段
/// 25 时按 unknown 保留并忽略(payload 为空),不影响既有
/// 消息;proto/littlelaw.proto 需同步补此字段定义。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectSignal {
    /// signal JSON 载荷字节(UTF-8)。
    pub data: Vec<u8>,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl DirectSignal {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, 1, &self.data, self.present >> 1 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.data = r.read_bytes()?.to_vec()
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkAuth {
    pub device_id: String,
    pub token: String,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl LinkAuth {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.device_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.token, self.present >> 2 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.device_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.token = r.read_string()?
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileFetchRequest {
    pub file_id: String,
    pub offset: i64,
    pub attempt: u32,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl FileFetchRequest {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.file_id, self.present >> 1 & 1 == 1);
        put_i64(&mut out, 2, self.offset, self.present >> 2 & 1 == 1);
        put_u32(&mut out, 3, self.attempt, self.present >> 3 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.file_id = r.read_string()?
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.offset = r.read_varint()? as i64
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.attempt = r.read_varint()? as u32
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileData {
    pub file_id: String,
    pub offset: i64,
    pub data: Vec<u8>,
    pub last: bool,
    pub attempt: u32,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl FileData {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.file_id, self.present >> 1 & 1 == 1);
        put_i64(&mut out, 2, self.offset, self.present >> 2 & 1 == 1);
        put_bytes(&mut out, 3, &self.data, self.present >> 3 & 1 == 1);
        put_bool(&mut out, 4, self.last, self.present >> 4 & 1 == 1);
        put_u32(&mut out, 5, self.attempt, self.present >> 5 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.file_id = r.read_string()?
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.offset = r.read_varint()? as i64
                }
                (3, 2) => {
                    msg.present |= 1u64 << 3;
                    msg.data = r.read_bytes()?.to_vec()
                }
                (4, 0) => {
                    msg.present |= 1u64 << 4;
                    msg.last = r.read_varint()? != 0
                }
                (5, 0) => {
                    msg.present |= 1u64 << 5;
                    msg.attempt = r.read_varint()? as u32
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileDataAck {
    pub file_id: String,
    pub acked_offset: i64,
    pub attempt: u32,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl FileDataAck {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.file_id, self.present >> 1 & 1 == 1);
        put_i64(&mut out, 2, self.acked_offset, self.present >> 2 & 1 == 1);
        put_u32(&mut out, 3, self.attempt, self.present >> 3 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.file_id = r.read_string()?
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.acked_offset = r.read_varint()? as i64
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.attempt = r.read_varint()? as u32
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallOffer {
    pub call_id: String,
    pub sdp: String,
    pub video: bool,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl CallOffer {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.call_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.sdp, self.present >> 2 & 1 == 1);
        put_bool(&mut out, 3, self.video, self.present >> 3 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.call_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.sdp = r.read_string()?
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.video = r.read_varint()? != 0
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallAnswer {
    pub call_id: String,
    pub sdp: String,
    pub accepted: bool,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl CallAnswer {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.call_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.sdp, self.present >> 2 & 1 == 1);
        put_bool(&mut out, 3, self.accepted, self.present >> 3 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.call_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.sdp = r.read_string()?
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.accepted = r.read_varint()? != 0
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallCandidate {
    pub call_id: String,
    pub candidate: String,
    pub sdp_mid: String,
    pub sdp_mline_index: i32,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl CallCandidate {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.call_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.candidate, self.present >> 2 & 1 == 1);
        put_str(&mut out, 3, &self.sdp_mid, self.present >> 3 & 1 == 1);
        put_i32(
            &mut out,
            4,
            self.sdp_mline_index,
            self.present >> 4 & 1 == 1,
        );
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.call_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.candidate = r.read_string()?
                }
                (3, 2) => {
                    msg.present |= 1u64 << 3;
                    msg.sdp_mid = r.read_string()?
                }
                (4, 0) => {
                    msg.present |= 1u64 << 4;
                    msg.sdp_mline_index = r.read_varint()? as i32
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallEnd {
    pub call_id: String,
    pub reason: String,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl CallEnd {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.call_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.reason, self.present >> 2 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.call_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.reason = r.read_string()?
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileOffer {
    pub file_id: String,
    pub name: String,
    pub size: i64,
    pub sha256_hex: String,
    pub mime: String,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl FileOffer {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.file_id, self.present >> 1 & 1 == 1);
        put_str(&mut out, 2, &self.name, self.present >> 2 & 1 == 1);
        put_i64(&mut out, 3, self.size, self.present >> 3 & 1 == 1);
        put_str(&mut out, 4, &self.sha256_hex, self.present >> 4 & 1 == 1);
        put_str(&mut out, 5, &self.mime, self.present >> 5 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.file_id = r.read_string()?
                }
                (2, 2) => {
                    msg.present |= 1u64 << 2;
                    msg.name = r.read_string()?
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.size = r.read_varint()? as i64
                }
                (4, 2) => {
                    msg.present |= 1u64 << 4;
                    msg.sha256_hex = r.read_string()?
                }
                (5, 2) => {
                    msg.present |= 1u64 << 5;
                    msg.mime = r.read_string()?
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileAnswer {
    pub file_id: String,
    pub accept: bool,
    pub offset: i64,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl FileAnswer {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.file_id, self.present >> 1 & 1 == 1);
        put_bool(&mut out, 2, self.accept, self.present >> 2 & 1 == 1);
        put_i64(&mut out, 3, self.offset, self.present >> 3 & 1 == 1);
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.file_id = r.read_string()?
                }
                (2, 0) => {
                    msg.present |= 1u64 << 2;
                    msg.accept = r.read_varint()? != 0
                }
                (3, 0) => {
                    msg.present |= 1u64 << 3;
                    msg.offset = r.read_varint()? as i64
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

// ------------------------------------------------------------ Envelope

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Hello(Hello),
    Chat(ChatMessage),
    ChatDeleted(ChatDeleted),
    Clipboard(ClipboardSync),
    FileOffer(FileOffer),
    FileAnswer(FileAnswer),
    FileCancel(FileCancel),
    SyncAck(SyncAck),
    Heartbeat(Heartbeat),
    LinkAuth(LinkAuth),
    FileFetch(FileFetchRequest),
    FileData(FileData),
    FileDataAck(FileDataAck),
    CallOffer(CallOffer),
    CallAnswer(CallAnswer),
    CallCandidate(CallCandidate),
    CallEnd(CallEnd),
    GroupSync(GroupSync),
    ReadReceipt(ReadReceipt),
    Reaction(ReactionUpdate),
    ProfileUpdate(ProfileUpdate),
    Noop(Noop),
    UnpairNotice(UnpairNotice),
    DirectSignal(DirectSignal),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Envelope {
    pub id: String,
    pub payload: Option<Payload>,
    /// 字段存在性位掩码(bit=字段号),见模块注释。
    pub present: u64,
    pub unknown: Vec<u8>,
}

impl Envelope {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.id, self.present >> 1 & 1 == 1);
        // oneof 子消息无条件写出:全默认时为空子消息,保留存在性。
        match &self.payload {
            None => {}
            Some(Payload::Hello(m)) => put_len_delim(&mut out, 2, &m.encode()),
            Some(Payload::Chat(m)) => put_len_delim(&mut out, 3, &m.encode()),
            Some(Payload::ChatDeleted(m)) => put_len_delim(&mut out, 4, &m.encode()),
            Some(Payload::Clipboard(m)) => put_len_delim(&mut out, 5, &m.encode()),
            Some(Payload::FileOffer(m)) => put_len_delim(&mut out, 6, &m.encode()),
            Some(Payload::FileAnswer(m)) => put_len_delim(&mut out, 7, &m.encode()),
            Some(Payload::FileCancel(m)) => put_len_delim(&mut out, 8, &m.encode()),
            Some(Payload::SyncAck(m)) => put_len_delim(&mut out, 9, &m.encode()),
            Some(Payload::Heartbeat(m)) => put_len_delim(&mut out, 10, &m.encode()),
            Some(Payload::LinkAuth(m)) => put_len_delim(&mut out, 11, &m.encode()),
            Some(Payload::FileFetch(m)) => put_len_delim(&mut out, 12, &m.encode()),
            Some(Payload::FileData(m)) => put_len_delim(&mut out, 13, &m.encode()),
            Some(Payload::FileDataAck(m)) => put_len_delim(&mut out, 14, &m.encode()),
            Some(Payload::CallOffer(m)) => put_len_delim(&mut out, 15, &m.encode()),
            Some(Payload::CallAnswer(m)) => put_len_delim(&mut out, 16, &m.encode()),
            Some(Payload::CallCandidate(m)) => put_len_delim(&mut out, 17, &m.encode()),
            Some(Payload::CallEnd(m)) => put_len_delim(&mut out, 18, &m.encode()),
            Some(Payload::GroupSync(m)) => put_len_delim(&mut out, 19, &m.encode()),
            Some(Payload::ReadReceipt(m)) => put_len_delim(&mut out, 20, &m.encode()),
            Some(Payload::Reaction(m)) => put_len_delim(&mut out, 21, &m.encode()),
            Some(Payload::ProfileUpdate(m)) => put_len_delim(&mut out, 22, &m.encode()),
            Some(Payload::Noop(m)) => put_len_delim(&mut out, 23, &m.encode()),
            Some(Payload::UnpairNotice(m)) => put_len_delim(&mut out, 24, &m.encode()),
            Some(Payload::DirectSignal(m)) => put_len_delim(&mut out, 25, &m.encode()),
        }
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
                (1, 2) => {
                    msg.present |= 1u64 << 1;
                    msg.id = r.read_string()?
                }
                (2, 2) => {
                    msg.payload = Some(Payload::Hello(Hello::decode(r.read_bytes()?)?));
                }
                (3, 2) => {
                    msg.payload = Some(Payload::Chat(ChatMessage::decode(r.read_bytes()?)?));
                }
                (4, 2) => {
                    msg.payload = Some(Payload::ChatDeleted(ChatDeleted::decode(r.read_bytes()?)?));
                }
                (5, 2) => {
                    msg.payload = Some(Payload::Clipboard(ClipboardSync::decode(r.read_bytes()?)?));
                }
                (6, 2) => {
                    msg.payload = Some(Payload::FileOffer(FileOffer::decode(r.read_bytes()?)?));
                }
                (7, 2) => {
                    msg.payload = Some(Payload::FileAnswer(FileAnswer::decode(r.read_bytes()?)?));
                }
                (8, 2) => {
                    msg.payload = Some(Payload::FileCancel(FileCancel::decode(r.read_bytes()?)?));
                }
                (9, 2) => {
                    msg.payload = Some(Payload::SyncAck(SyncAck::decode(r.read_bytes()?)?));
                }
                (10, 2) => {
                    msg.payload = Some(Payload::Heartbeat(Heartbeat::decode(r.read_bytes()?)?));
                }
                (11, 2) => {
                    msg.payload = Some(Payload::LinkAuth(LinkAuth::decode(r.read_bytes()?)?));
                }
                (12, 2) => {
                    msg.payload = Some(Payload::FileFetch(FileFetchRequest::decode(
                        r.read_bytes()?,
                    )?));
                }
                (13, 2) => {
                    msg.payload = Some(Payload::FileData(FileData::decode(r.read_bytes()?)?));
                }
                (14, 2) => {
                    msg.payload = Some(Payload::FileDataAck(FileDataAck::decode(r.read_bytes()?)?));
                }
                (15, 2) => {
                    msg.payload = Some(Payload::CallOffer(CallOffer::decode(r.read_bytes()?)?));
                }
                (16, 2) => {
                    msg.payload = Some(Payload::CallAnswer(CallAnswer::decode(r.read_bytes()?)?));
                }
                (17, 2) => {
                    msg.payload = Some(Payload::CallCandidate(CallCandidate::decode(
                        r.read_bytes()?,
                    )?));
                }
                (18, 2) => {
                    msg.payload = Some(Payload::CallEnd(CallEnd::decode(r.read_bytes()?)?));
                }
                (19, 2) => {
                    msg.payload = Some(Payload::GroupSync(GroupSync::decode(r.read_bytes()?)?));
                }
                (20, 2) => {
                    msg.payload = Some(Payload::ReadReceipt(ReadReceipt::decode(r.read_bytes()?)?));
                }
                (21, 2) => {
                    msg.payload = Some(Payload::Reaction(ReactionUpdate::decode(r.read_bytes()?)?));
                }
                (22, 2) => {
                    msg.payload = Some(Payload::ProfileUpdate(ProfileUpdate::decode(
                        r.read_bytes()?,
                    )?));
                }
                (23, 2) => {
                    msg.payload = Some(Payload::Noop(Noop::decode(r.read_bytes()?)?));
                }
                (24, 2) => {
                    msg.payload = Some(Payload::UnpairNotice(UnpairNotice::decode(
                        r.read_bytes()?,
                    )?));
                }
                (25, 2) => {
                    msg.payload = Some(Payload::DirectSignal(DirectSignal::decode(
                        r.read_bytes()?,
                    )?));
                }
                _ => {
                    r.skip(wire)?;
                    msg.unknown.extend_from_slice(&data[start..r.pos]);
                }
            }
        }
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_format<T>(r: Result<T>) -> bool {
        matches!(r, Err(Error::Format(_)))
    }

    #[test]
    fn defaults_are_omitted() {
        assert!(Hello::default().encode().is_empty());
        assert!(ChatMessage::default().encode().is_empty());
        assert!(Envelope::default().encode().is_empty());
        // oneof 全默认子消息仍写出空子消息(tag 0x12 + 长度 0)。
        let env = Envelope {
            id: String::new(),
            payload: Some(Payload::Hello(Hello::default())),
            present: 0,
            unknown: Vec::new(),
        };
        assert_eq!(env.encode(), vec![0x12, 0x00]);
        assert_eq!(Envelope::decode(&[0x12, 0x00]).unwrap(), env);
    }

    #[test]
    fn explicit_false_bool_roundtrips_as_false() {
        // 回归:present 位强制写出的 false 不得变 true
        // (clear_all/accepted/video 等所有 bool 字段)。
        let del = ChatDeleted {
            op_seq: 0,
            msg_ids: vec!["m1".to_owned()],
            clear_all: false,
            conv_peer: String::new(),
            group_id: String::new(),
            present: (1 << 2) | (1 << 3) | (1 << 4),
            unknown: Vec::new(),
        };
        let back = ChatDeleted::decode(&del.encode()).unwrap();
        assert!(!back.clear_all, "clear_all=false 不得上线变 true");
        assert_eq!(back.msg_ids, vec!["m1".to_owned()]);
        let clear = ChatDeleted {
            clear_all: true,
            ..del.clone()
        };
        assert!(ChatDeleted::decode(&clear.encode()).unwrap().clear_all);
    }

    #[test]
    fn golden_envelope_bytes() {
        let env = Envelope {
            id: "a".to_owned(),
            payload: Some(Payload::Hello(Hello {
                applied_peer_seq: 1,
                epoch: 2,
                present: 6,
                unknown: Vec::new(),
            })),
            present: 2,
            unknown: Vec::new(),
        };
        assert_eq!(
            env.encode(),
            vec![0x0a, 0x01, b'a', 0x12, 0x04, 0x08, 0x01, 0x10, 0x02]
        );
        assert_eq!(Envelope::decode(&env.encode()).unwrap(), env);
    }

    #[test]
    fn negative_ints_are_ten_byte_varints() {
        let hello = Hello {
            applied_peer_seq: -1,
            epoch: 0,
            present: 2,
            unknown: Vec::new(),
        };
        let mut want = vec![0x08];
        want.extend_from_slice(&[0xff; 9]);
        want.push(0x01);
        assert_eq!(hello.encode(), want);
        assert_eq!(Hello::decode(&want).unwrap(), hello);

        // 负 int32 符号扩展,同样 10 字节(kind 为字段 5,tag 0x28)。
        let chat = ChatMessage {
            kind: -1,
            ..Default::default()
        };
        let mut want = vec![0x28];
        want.extend_from_slice(&[0xff; 9]);
        want.push(0x01);
        assert_eq!(chat.encode(), want);
        assert_eq!(ChatMessage::decode(&want).unwrap().kind, -1);

        let min = ChatMessage {
            kind: i32::MIN,
            duration_ms: i32::MAX,
            present: (1 << 5) | (1 << 14),
            ..Default::default()
        };
        assert_eq!(ChatMessage::decode(&min.encode()).unwrap(), min);
    }

    #[test]
    fn unknown_fields_preserved_after_known() {
        // 未知字段 99 varint 150 在前,已知字段 1 = 5 在后。
        let raw_unknown = [0x98, 0x06, 0x96, 0x01];
        let mut input = raw_unknown.to_vec();
        input.extend_from_slice(&[0x08, 0x05]);
        let hello = Hello::decode(&input).unwrap();
        assert_eq!(hello.applied_peer_seq, 5);
        assert_eq!(hello.unknown, raw_unknown);
        // 重编码:已知字段在前,未知原始字节附后。
        let mut want = vec![0x08, 0x05];
        want.extend_from_slice(&raw_unknown);
        assert_eq!(hello.encode(), want);

        // 未知 length-delimited / fixed32 / fixed64 同样原样保留。
        let input = [
            0x52, 0x02, 0xaa, 0xbb, // 字段 10, wire 2
            0x5d, 1, 2, 3, 4, // 字段 11, wire 5
            0x61, 1, 2, 3, 4, 5, 6, 7, 8, // 字段 12, wire 1
        ];
        let noop = Noop::decode(&input).unwrap();
        assert_eq!(noop.unknown, input);
        assert_eq!(noop.encode(), input);

        // 已知字段号但 wire type 不符:按未知字段保留。
        let hello = Hello::decode(&[0x0a, 0x01, 0x07]).unwrap();
        assert_eq!(hello.applied_peer_seq, 0);
        assert_eq!(hello.encode(), vec![0x0a, 0x01, 0x07]);
    }

    #[test]
    fn last_wins_singular_and_oneof() {
        let hello = Hello::decode(&[0x08, 0x01, 0x08, 0x02]).unwrap();
        assert_eq!(hello.applied_peer_seq, 2);

        // hello(字段 2)后跟 noop(字段 23,tag varint ba 01):整体替换。
        let env =
            Envelope::decode(&[0x12, 0x02, 0x08, 0x01, 0xba, 0x01, 0x02, 0x08, 0x07]).unwrap();
        assert_eq!(
            env.payload,
            Some(Payload::Noop(Noop {
                op_seq: 7,
                present: 2,
                unknown: Vec::new()
            }))
        );
    }

    #[test]
    fn repeated_strings_keep_empty_entries() {
        let del = ChatDeleted {
            op_seq: 3,
            msg_ids: vec!["a".to_owned(), String::new(), "b".to_owned()],
            present: (1 << 1) | (1 << 2),
            ..Default::default()
        };
        let bytes = del.encode();
        // 空串条目写 tag 0x12 + 长度 0,不省略。
        assert!(bytes.windows(2).any(|w| w == [0x12, 0x00]));
        assert_eq!(ChatDeleted::decode(&bytes).unwrap(), del);
    }

    #[test]
    fn bool_nonzero_is_true_and_reencodes_as_one() {
        let hb = Heartbeat::decode(&[0x10, 0x02]).unwrap();
        assert!(hb.reply);
        assert_eq!(hb.encode(), vec![0x10, 0x01]);
    }

    #[test]
    fn roundtrip_full_chat_message() {
        let chat = ChatMessage {
            msg_id: "m1".to_owned(),
            op_seq: 42,
            lamport: 7,
            created_at_ms: 1_700_000_000_000,
            kind: 4,
            text: "你好".to_owned(),
            file_id: "f1".to_owned(),
            file_name: "a.ogg".to_owned(),
            file_size: 123_456,
            file_sha256: "ab".repeat(32),
            conv_peer: "peer".to_owned(),
            sender: "me".to_owned(),
            group_id: "g1".to_owned(),
            duration_ms: 3_000,
            read: true,
            entities: "[]".to_owned(),
            expire_after_sec: 60,
            album_id: "al".to_owned(),
            spoiler: true,
            edited: true,
            present: 2097150,
            unknown: Vec::new(),
        };
        let env = Envelope {
            id: "e1".to_owned(),
            payload: Some(Payload::Chat(chat)),
            present: 2,
            unknown: Vec::new(),
        };
        assert_eq!(Envelope::decode(&env.encode()).unwrap(), env);
    }

    #[test]
    fn malformed_inputs_are_format_errors() {
        // 截断:varint 无后续字节 / 续位后 EOF。
        assert!(is_format(Hello::decode(&[0x08])));
        assert!(is_format(Hello::decode(&[0x08, 0x80])));
        // 截断:length-delimited 长度超出剩余。
        assert!(is_format(ChatMessage::decode(&[0x0a, 0x05, b'a'])));
        // 截断:未知 fixed64 不足 8 字节。
        assert!(is_format(Noop::decode(&[0x61, 0x01, 0x02])));
        // 非法 wire type 3 / 4 / 6 / 7(字段 1)。
        for tag in [0x0b, 0x0c, 0x0e, 0x0f] {
            assert!(is_format(Hello::decode(&[tag])), "tag {tag:#x}");
        }
        // 字段号 0。
        assert!(is_format(Hello::decode(&[0x00])));
        // varint 溢出:11 字节 / 第 10 字节超出 1 位。
        let mut over = vec![0x08];
        over.extend_from_slice(&[0xff; 10]);
        over.push(0x01);
        assert!(is_format(Hello::decode(&over)));
        let mut over = vec![0x08];
        over.extend_from_slice(&[0xff; 9]);
        over.push(0x02);
        assert!(is_format(Hello::decode(&over)));
        // 字符串非法 UTF-8。
        assert!(is_format(ChatMessage::decode(&[0x0a, 0x01, 0xff])));
        // 子消息内部损坏向上传播。
        assert!(is_format(Envelope::decode(&[0x12, 0x01, 0x08])));
    }
}
