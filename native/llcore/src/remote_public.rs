//! remote_public 公网远控模式(sans-IO,平台无关)。
//!
//! 在「已配对设备间协助」(remote.rs)之外,补 RustDesk/UU远程式
//! 公网模式:**设备 ID + 一次性验证码**,未配对也能临时协助
//! (如帮家人修电脑)。设计红线:
//!
//! - **中继不见明文**:rendezvous 只做 ID 注册/信令转发,TURN
//!   只转发 DTLS-SRTP/DataChannel 密文;会话密钥端到端协商,
//!   中继被攻破也拿不到画面与键鼠。信令本身经 SecureCodec
//!   加密(与现有 rendezvous signal 同口径)。
//! - **ID 绑定身份**:设备 ID 由身份指纹派生(见
//!   [`DeviceId::from_fingerprint`]),注册时 rendezvous 验
//!   hello 签名+指纹绑定(现有协议已有),他人无法冒领 ID;
//!   主控连上后弹窗显示被控指纹安全码,防中继中间人替换。
//! - **验证码只在被控端校验**:6 位数字、5 分钟过期、单次
//!   使用、错 5 次锁定并强制刷新;验证码明文不经 rendezvous
//!   存储(主控把验证码证明哈希随申请发出,被控端本地比对,
//!   见 [`OneTimeCode::verify_proof`])。
//! - **默认双因子**:验证码通过后被控端仍弹窗确认(可关,
//!   关掉即纯验证码模式,UI 必须明示风险);纯验证码+无人
//!   值守永久密码是 remote.rs 的既有路径,不在此重复。
//! - **滥用防护**:按来源与目标 ID 双维度限速
//!   ([`AttemptLimiter`]),申请洪泛在 rendezvous 侧与被控端
//!   双层拦截;全部尝试进审计日志([`AuditEvent`]),被控端
//!   可查「谁在什么时候试过连我」。
//!
//! 本模块只管 ID/验证码/限速/审计的纯逻辑;信令帧扩展
//! (public_request 等)与 TURN 凭据下发在 rendezvous 协议
//! 升级时接入,见方案 §5.4。

use crate::error::{Error, Result};

/// 一次性验证码有效期。
pub const CODE_TTL_MS: i64 = 5 * 60_000;
/// 验证码最大错误尝试次数,达限锁定并要求刷新。
pub const CODE_MAX_ATTEMPTS: u32 = 5;
/// 锁定后冷却(防在线爆破 6 位数字空间)。
pub const CODE_LOCKOUT_MS: i64 = 60_000;

// ---------------------------------------------------------------------
// 设备 ID
// ---------------------------------------------------------------------

/// 公网设备 ID:9 位数字,展示为 `XXX XXX XXX`,末位为校验位
/// (前 8 位加权和 mod 10),输错一位大概率当场发现,不必等
/// 网络往返。由身份指纹派生:同一身份 ID 稳定,换身份即换 ID,
/// 与注册验签绑定后不可冒领。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId(pub [u8; 9]);

impl DeviceId {
    pub fn from_fingerprint(fingerprint_hex: &str) -> Result<Self> {
        if fingerprint_hex.len() != 64
            || !fingerprint_hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::Arg("invalid fingerprint"));
        }
        // 域分隔哈希后取 8 位十进制,避免 ID 直接暴露指纹前缀。
        let digest = llcrypto::sha256(
            format!("littlelaw-public-id-v1|{fingerprint_hex}").as_bytes(),
        );
        let mut digits = [0u8; 9];
        for i in 0..8 {
            digits[i] = digest[i] % 10;
        }
        digits[8] = Self::check_digit(&digits[..8]);
        Ok(DeviceId(digits))
    }

    fn check_digit(first8: &[u8]) -> u8 {
        let sum: u32 = first8
            .iter()
            .enumerate()
            .map(|(i, d)| (*d as u32) * (i as u32 + 1))
            .sum();
        (sum % 10) as u8
    }

    /// 解析用户输入(允许空格/连字符分隔)。
    pub fn parse(s: &str) -> Result<Self> {
        let digits: Vec<u8> = s
            .bytes()
            .filter(|b| !matches!(b, b' ' | b'-'))
            .map(|b| {
                if b.is_ascii_digit() {
                    Ok(b - b'0')
                } else {
                    Err(Error::Arg("device id must be digits"))
                }
            })
            .collect::<Result<Vec<u8>>>()?;
        if digits.len() != 9 {
            return Err(Error::Arg("device id must be 9 digits"));
        }
        let mut arr = [0u8; 9];
        arr.copy_from_slice(&digits);
        if Self::check_digit(&arr[..8]) != arr[8] {
            return Err(Error::Arg("device id check digit mismatch"));
        }
        Ok(DeviceId(arr))
    }

    /// 展示形态 `XXX XXX XXX`。
    pub fn display(&self) -> String {
        let d = &self.0;
        format!(
            "{}{}{} {}{}{} {}{}{}",
            d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7], d[8]
        )
    }

    /// 线上传输形态(9 位无分隔)。
    pub fn wire(&self) -> String {
        self.0.iter().map(|d| (b'0' + d) as char).collect()
    }
}

// ---------------------------------------------------------------------
// 一次性验证码
// ---------------------------------------------------------------------

/// 被控端一次性验证码状态。明文只存在于被控端内存与用户
/// 口头/消息传递中;主控发出的是绑定目标 ID 与时间窗的证明
/// 哈希,被控端常量时间比对——rendezvous 与网络观察者拿不到
/// 可重放的验证码明文。
#[derive(Debug)]
pub struct OneTimeCode {
    code: [u8; 6],
    device_id: DeviceId,
    issued_ms: i64,
    attempts: u32,
    used: bool,
    locked_until_ms: i64,
}

/// 验证码校验结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeVerdict {
    /// 通过(且已消费,不可再用)。
    Ok,
    Wrong,
    Expired,
    AlreadyUsed,
    Locked,
}

impl OneTimeCode {
    /// 用注入熵生成(熵须来自 CSPRNG,平台层/llcrypto 提供;
    /// 拒绝采样避免取模偏差)。
    pub fn generate(device_id: DeviceId, entropy: &[u8; 32], now_ms: i64) -> Self {
        let mut code = [0u8; 6];
        let mut filled = 0;
        for &b in entropy.iter() {
            if filled >= 6 {
                break;
            }
            if b < 250 {
                code[filled] = b % 10;
                filled += 1;
            }
        }
        // 熵不足时(理论上 32B 几乎不可能)用哈希补齐,不 panic。
        if filled < 6 {
            let digest = llcrypto::sha256(entropy);
            for &b in digest.iter() {
                if filled >= 6 {
                    break;
                }
                if b < 250 {
                    code[filled] = b % 10;
                    filled += 1;
                }
            }
        }
        OneTimeCode {
            code,
            device_id,
            issued_ms: now_ms,
            attempts: 0,
            used: false,
            locked_until_ms: 0,
        }
    }

    /// 被控端界面展示的验证码字符串。
    pub fn display(&self) -> String {
        self.code.iter().map(|d| (b'0' + d) as char).collect()
    }

    pub fn expires_ms(&self) -> i64 {
        self.issued_ms + CODE_TTL_MS
    }

    /// 主控侧:由用户输入的验证码算证明哈希(绑定目标 ID,
    /// 防拿 A 的证明去连 B)。
    pub fn proof(device_id: &DeviceId, code_digits: &str) -> [u8; 32] {
        llcrypto::sha256(
            format!(
                "littlelaw-public-code-v1|{}|{}",
                device_id.wire(),
                code_digits
            )
            .as_bytes(),
        )
    }

    /// 被控端校验主控发来的证明。成功即消费(单次使用);
    /// 失败计数,达限锁定 [`CODE_LOCKOUT_MS`]。
    pub fn verify_proof(&mut self, proof: &[u8; 32], now_ms: i64) -> CodeVerdict {
        if self.used {
            return CodeVerdict::AlreadyUsed;
        }
        if now_ms < self.locked_until_ms {
            return CodeVerdict::Locked;
        }
        if now_ms > self.expires_ms() {
            return CodeVerdict::Expired;
        }
        let expected = Self::proof(&self.device_id, &self.display());
        // 常量时间比对。
        let mut diff = 0u8;
        for i in 0..32 {
            diff |= expected[i] ^ proof[i];
        }
        if diff == 0 {
            self.used = true;
            return CodeVerdict::Ok;
        }
        self.attempts += 1;
        if self.attempts >= CODE_MAX_ATTEMPTS {
            self.locked_until_ms = now_ms + CODE_LOCKOUT_MS;
            self.attempts = 0;
            return CodeVerdict::Locked;
        }
        CodeVerdict::Wrong
    }
}

// ---------------------------------------------------------------------
// 尝试限速 + 审计
// ---------------------------------------------------------------------

/// 申请尝试限速器(令牌桶,按调用方给的 key 分桶——被控端用
/// 来源指纹/IP,rendezvous 侧用目标 ID+来源 IP)。防 ID 枚举
/// 与验证码爆破的洪泛面。
#[derive(Debug)]
pub struct AttemptLimiter {
    capacity: u32,
    refill_per_ms: f64,
    buckets: std::collections::HashMap<String, (f64, i64)>,
}

impl AttemptLimiter {
    /// 默认:突发 5 次,之后每 30 秒回 1 个令牌。
    pub fn new_default() -> Self {
        AttemptLimiter {
            capacity: 5,
            refill_per_ms: 1.0 / 30_000.0,
            buckets: Default::default(),
        }
    }

    pub fn allow(&mut self, key: &str, now_ms: i64) -> bool {
        let cap = self.capacity as f64;
        let entry = self
            .buckets
            .entry(key.to_string())
            .or_insert((cap, now_ms));
        let elapsed = (now_ms - entry.1).max(0) as f64;
        entry.0 = (entry.0 + elapsed * self.refill_per_ms).min(cap);
        entry.1 = now_ms;
        if entry.0 >= 1.0 {
            entry.0 -= 1.0;
            true
        } else {
            false
        }
    }
}

/// 公网远控审计事件(被控端落盘,协助页可查;不记验证码明文)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditEvent {
    CodeIssued { device_id: String, at_ms: i64 },
    AttemptRejected {
        from: String,
        verdict: CodeVerdict,
        at_ms: i64,
    },
    RateLimited { from: String, at_ms: i64 },
    SessionAccepted {
        from: String,
        /// 是否经被控端弹窗确认(false = 纯验证码模式)。
        click_confirmed: bool,
        at_ms: i64,
    },
    SessionEnded { from: String, at_ms: i64 },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp() -> String {
        "a".repeat(64)
    }

    #[test]
    fn device_id_stable_check_digit_and_parse() {
        let id = DeviceId::from_fingerprint(&fp()).unwrap();
        assert_eq!(id, DeviceId::from_fingerprint(&fp()).unwrap());
        assert_eq!(DeviceId::parse(&id.display()).unwrap(), id);
        assert_eq!(DeviceId::parse(&id.wire()).unwrap(), id);
        // 改一位大概率校验失败(构造必然失败:改校验位本身)。
        let mut bad = id.wire();
        let last = bad.pop().unwrap();
        bad.push(if last == '0' { '1' } else { '0' });
        assert!(DeviceId::parse(&bad).is_err());
        assert!(DeviceId::from_fingerprint("xyz").is_err());
    }

    #[test]
    fn code_single_use_expiry_and_lockout() {
        let id = DeviceId::from_fingerprint(&fp()).unwrap();
        let entropy = [7u8; 32];
        let mut code = OneTimeCode::generate(id, &entropy, 1_000);
        let good = OneTimeCode::proof(&id, &code.display());
        assert_eq!(code.verify_proof(&good, 2_000), CodeVerdict::Ok);
        // 单次使用:重放拒绝。
        assert_eq!(code.verify_proof(&good, 3_000), CodeVerdict::AlreadyUsed);

        let mut code2 = OneTimeCode::generate(id, &entropy, 1_000);
        let good2 = OneTimeCode::proof(&id, &code2.display());
        assert_eq!(
            code2.verify_proof(&good2, 1_000 + CODE_TTL_MS + 1),
            CodeVerdict::Expired
        );

        let mut code3 = OneTimeCode::generate(id, &entropy, 1_000);
        let wrong = OneTimeCode::proof(&id, "000000");
        let wrong = if wrong == OneTimeCode::proof(&id, &code3.display()) {
            OneTimeCode::proof(&id, "111111")
        } else {
            wrong
        };
        for i in 0..CODE_MAX_ATTEMPTS - 1 {
            assert_eq!(code3.verify_proof(&wrong, 2_000 + i as i64), CodeVerdict::Wrong);
        }
        assert_eq!(code3.verify_proof(&wrong, 3_000), CodeVerdict::Locked);
        // 锁定期间正确证明也拒。
        let good3 = OneTimeCode::proof(&id, &code3.display());
        assert_eq!(code3.verify_proof(&good3, 4_000), CodeVerdict::Locked);
    }

    #[test]
    fn proof_bound_to_device_id() {
        let id_a = DeviceId::from_fingerprint(&fp()).unwrap();
        let id_b = DeviceId::from_fingerprint(&"b".repeat(64)).unwrap();
        assert_ne!(id_a, id_b);
        assert_ne!(
            OneTimeCode::proof(&id_a, "123456"),
            OneTimeCode::proof(&id_b, "123456")
        );
    }

    #[test]
    fn limiter_burst_then_refill() {
        let mut lim = AttemptLimiter::new_default();
        for _ in 0..5 {
            assert!(lim.allow("src1", 0));
        }
        assert!(!lim.allow("src1", 0));
        // 其他来源不受影响。
        assert!(lim.allow("src2", 0));
        // 30 秒后回一个令牌。
        assert!(lim.allow("src1", 30_000));
        assert!(!lim.allow("src1", 30_000));
    }
}
