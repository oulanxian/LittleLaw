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
//! 真流程(本文件下半部):被控端以 9 位 ID 本身作为
//! rendezvous 别名 deviceId 注册(同证书同指纹,服务端
//! TOFU 绑定 9 位 ID→指纹,无需服务端改协议),主控按
//! ID 拨号:hello(临时公钥)→ challenge(被控证书+签名
//! 绑定临时公钥,主控先验「指纹派生 ID == 所拨 ID」才
//! 发验证码证明)→ auth(ECDH 会话加密内含主控证书/
//! 签名/挑战绑定验证码证明/RemoteRequest)→ 被控校验
//! 验证码+限速+审计 → 弹窗确认(或纯验证码)→ Accept
//! → 键鼠 Input 全程会话加密经中继 signal 通道往返。
//! 复用 remote.rs 双状态机做授权/能力/权限/序号门控,
//! 本模块只做公网握手与通道加密。媒体(WebRTC)不在
//! 此通道,键鼠通道就绪后由平台层另行协商。
//!
//! 诚实边界:9 位 ID 只有 8 位有效熵,是定位符不是
//! 认证符——抢注/碰撞时主控靠「指纹派生校验+验证码+
//! 安全码」识破冒领者(冒领者指纹派生不出所拨 ID 时
//! 主控在发证明前即断开);hello/challenge 元数据与
//! 被控证书对中继和拨号者可见(证书 CN 含主 deviceId,
//! 公网模式开启窗口内可被拨号者获知),验证码证明与
//! 会话内容对中继不可见、不可重放、不可离线爆破
//! (证明绑定本次握手 transcript 且只在 ECDH 加密内
//! 传输,冒领者拿不到证明材料)。

use std::collections::HashSet;

use crate::crypto::SecureCodec;
use crate::error::{Error, Result};
use crate::identity::{fingerprint_of_cert_pem, Identity};
use crate::json::{self, Value};
use crate::remote::{
    ControllerConfig, ControllerEvent, HostConfig, HostEvent, InputEvent, PendingRequest,
    RemoteController, RemoteHost, RemoteMessage, RequestMode, RequestOptions, SessionInfo,
};
use crate::util::{base64_decode, base64_encode, hex_decode, hex_encode};

/// 公网中继(圣克拉拉 Go rendezvous,wss 9443;healthz/
/// 握手公网验证过)。与 rendezvous::DEFAULT_URL(443)
/// 不同口,公网远控别名与拨号默认走此址,壳可覆盖。
pub const PUBLIC_RELAY_URL: &str = "wss://littlelaw.joywiki.cc:9443/ws";
/// 公网信令载荷 kind(rendezvous raw 通道只放行此 kind)。
pub const PUBLIC_SIGNAL_KIND: &str = "remote_public";
/// hello→auth 握手完成期限,超时作废(防半开占用)。
pub const HANDSHAKE_TIMEOUT_MS: i64 = 30_000;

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
        if fingerprint_hex.len() != 64 || !fingerprint_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Arg("invalid fingerprint"));
        }
        // 域分隔哈希后取 8 位十进制,避免 ID 直接暴露指纹前缀。
        let digest =
            llcrypto::sha256(format!("littlelaw-public-id-v1|{fingerprint_hex}").as_bytes());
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

impl CodeVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            CodeVerdict::Ok => "ok",
            CodeVerdict::Wrong => "wrong_code",
            CodeVerdict::Expired => "code_expired",
            CodeVerdict::AlreadyUsed => "code_used",
            CodeVerdict::Locked => "code_locked",
        }
    }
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
    /// 防拿 A 的证明去连 B)。**此裸证明不得上线**:6 位
    /// 空间可被拿到证明者离线爆破且可重放;线上只发
    /// [`OneTimeCode::challenge_proof`](绑定本次握手
    /// transcript)且只在 ECDH 会话加密内传输。本函数
    /// 保留作本地比对/测试基准。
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

    /// 线上验证码证明:绑定目标 ID + 本次握手 transcript
    /// (含双方临时公钥与双 nonce),换一次握手证明即失效,
    /// 不可重放到真被控端;且只在会话加密内传输,中继与
    /// 冒领者拿不到可离线爆破的材料。
    pub fn challenge_proof(
        device_id: &DeviceId,
        code_digits: &str,
        transcript: &[u8; 32],
    ) -> [u8; 32] {
        llcrypto::sha256(
            format!(
                "littlelaw-public-code-challenge-v1|{}|{}|{}",
                device_id.wire(),
                code_digits,
                hex_encode(transcript)
            )
            .as_bytes(),
        )
    }

    /// 被控端校验裸证明(本地/测试路径)。成功即消费
    /// (单次使用);失败计数,达限锁定 [`CODE_LOCKOUT_MS`]。
    pub fn verify_proof(&mut self, proof: &[u8; 32], now_ms: i64) -> CodeVerdict {
        let expected = Self::proof(&self.device_id, &self.display());
        self.verify_expected(proof, &expected, now_ms)
    }

    /// 被控端校验线上挑战证明(真流程路径),计数/锁定/
    /// 过期/单次语义与 [`OneTimeCode::verify_proof`] 一致。
    pub fn verify_challenge_proof(
        &mut self,
        proof: &[u8; 32],
        transcript: &[u8; 32],
        now_ms: i64,
    ) -> CodeVerdict {
        let expected = Self::challenge_proof(&self.device_id, &self.display(), transcript);
        self.verify_expected(proof, &expected, now_ms)
    }

    fn verify_expected(
        &mut self,
        proof: &[u8; 32],
        expected: &[u8; 32],
        now_ms: i64,
    ) -> CodeVerdict {
        if self.used {
            return CodeVerdict::AlreadyUsed;
        }
        if now_ms < self.locked_until_ms {
            return CodeVerdict::Locked;
        }
        if now_ms > self.expires_ms() {
            return CodeVerdict::Expired;
        }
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
        let entry = self.buckets.entry(key.to_string()).or_insert((cap, now_ms));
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
    CodeIssued {
        device_id: String,
        at_ms: i64,
    },
    AttemptRejected {
        from: String,
        verdict: CodeVerdict,
        at_ms: i64,
    },
    RateLimited {
        from: String,
        at_ms: i64,
    },
    SessionAccepted {
        from: String,
        /// 是否经被控端弹窗确认(false = 纯验证码模式)。
        click_confirmed: bool,
        at_ms: i64,
    },
    SessionEnded {
        from: String,
        at_ms: i64,
    },
}

// ---------------------------------------------------------------------
// 真流程:公网握手 + 会话通道(sans-IO,信令载荷进出)
// ---------------------------------------------------------------------

/// 一条待发公网信令:to 为 rendezvous deviceId(被控别名
/// 9 位 wire 或主控主 deviceId),payload 经
/// rendezvous::RendezvousClient::send_public_signal 发出。
#[derive(Debug, Clone, PartialEq)]
pub struct OutSignal {
    pub to: String,
    pub payload: Value,
}

/// 公网流程事件(壳 UI/注入层消费;Host/Controller 为
/// remote.rs 双状态机原事件,门控口径与已配对路径一致)。
#[derive(Debug, Clone, PartialEq)]
pub enum PublicEvent {
    /// 被控:验证码通过、申请进待授权(click_required=true
    /// 时壳弹窗,用户点确认后调 PublicHost::respond)。
    HostRequested {
        pending: PendingRequest,
        from_device_id: String,
        click_required: bool,
    },
    /// 被控:验证码校验未通过(已计数/可能已锁定,进审计)。
    HostCodeRejected {
        from: String,
        verdict: CodeVerdict,
    },
    /// 被控:来源触发尝试限速,已回 rate_limited 并审计。
    HostRateLimited {
        from: String,
    },
    Host(HostEvent),
    /// 主控:被控身份已验(指纹派生 ID 与所拨一致且签名
    /// 绑定临时公钥),安全码供 UI 展示核对。
    ControllerHostVerified {
        fingerprint: String,
        safety_code: String,
    },
    /// 主控:被控回验证码未通过 verdict(wrong_code 等)。
    ControllerCodeRejected {
        verdict: String,
    },
    /// 主控:握手前被拒/身份不符/超时(reason 机器可读)。
    ControllerRejected {
        reason: String,
    },
    Controller(ControllerEvent),
    /// 畸形/不合状态的信令被丢弃(不回包,防放大)。
    Dropped {
        detail: String,
    },
}

/// 一次推进的产出:待发信令 + 事件。
#[derive(Debug, Default)]
pub struct PublicOutcome {
    pub send: Vec<OutSignal>,
    pub events: Vec<PublicEvent>,
}

impl PublicOutcome {
    fn dropped(detail: &str) -> PublicOutcome {
        PublicOutcome {
            send: Vec::new(),
            events: vec![PublicEvent::Dropped {
                detail: detail.to_string(),
            }],
        }
    }
}

/// 载荷是否为公网远控信令。
pub fn is_public_signal(payload: &Value) -> bool {
    payload.get("kind").and_then(|k| k.as_str()) == Some(PUBLIC_SIGNAL_KIND)
}

/// 被控别名身份:同证书/私钥/指纹,deviceId 换成 9 位
/// 公网 ID。rendezvous hello 以此注册,服务端 TOFU 把
/// 9 位 ID 绑到本机指纹;主控按 ID 拨号即达此连接。
pub fn alias_identity(identity: &Identity) -> Result<Identity> {
    let public_id = DeviceId::from_fingerprint(&identity.fingerprint)?;
    let mut alias = identity.clone();
    alias.device_id = public_id.wire();
    Ok(alias)
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn make_payload(role: &str, phase: &str, extra: Vec<(&str, Value)>) -> Value {
    let mut pairs = vec![
        ("kind", Value::str(PUBLIC_SIGNAL_KIND)),
        ("v", Value::int(1)),
        ("role", Value::str(role)),
        ("phase", Value::str(phase)),
    ];
    pairs.extend(extra);
    obj(pairs)
}

fn transcript_hash(
    public_id: &DeviceId,
    controller_device_id: &str,
    eph_controller: &[u8; 65],
    eph_host: &[u8; 65],
    nonce_controller: &[u8],
    nonce_host: &[u8],
) -> [u8; 32] {
    llcrypto::sha256(
        format!(
            "littlelaw-public-transcript-v1|{}|{}|{}|{}|{}|{}",
            public_id.wire(),
            controller_device_id,
            hex_encode(eph_controller),
            hex_encode(eph_host),
            hex_encode(nonce_controller),
            hex_encode(nonce_host)
        )
        .as_bytes(),
    )
}

fn session_codec(shared: &[u8; 32], transcript: &[u8; 32]) -> SecureCodec {
    let mut material = b"littlelaw-public-session-v1|".to_vec();
    material.extend_from_slice(shared);
    material.extend_from_slice(transcript);
    SecureCodec::new(&hex_encode(&llcrypto::sha256(&material)))
}

/// 已建立的会话加密通道(AAD 绑定收发 rendezvous id 与
/// transcript,防跨会话/反射重放)。
struct Channel {
    peer_device_id: String,
    peer_fingerprint: String,
    codec: SecureCodec,
    transcript: [u8; 32],
}

impl Channel {
    fn aad(&self, from_id: &str, to_id: &str) -> Vec<u8> {
        format!(
            "ll-public-v1|{}|{}|{}",
            from_id,
            to_id,
            hex_encode(&self.transcript)
        )
        .into_bytes()
    }

    fn seal(
        &self,
        role: &str,
        phase: &str,
        from_id: &str,
        to_id: &str,
        inner: &Value,
    ) -> Result<Value> {
        let packed = self
            .codec
            .encrypt(inner.to_json().as_bytes(), &self.aad(from_id, to_id))?;
        Ok(make_payload(
            role,
            phase,
            vec![("dataBase64", Value::str(base64_encode(&packed)))],
        ))
    }

    fn open(&self, payload: &Value, from_id: &str, to_id: &str) -> Result<Value> {
        let data = payload
            .get("dataBase64")
            .and_then(|v| v.as_str())
            .ok_or(Error::Arg("public signal missing dataBase64"))?;
        let packed = base64_decode(data)?;
        let plain = self.codec.decrypt(&packed, &self.aad(from_id, to_id))?;
        let text =
            std::str::from_utf8(&plain).map_err(|_| Error::Format("public inner not utf8"))?;
        let inner = json::parse(text)?;
        if !inner.is_object() {
            return Err(Error::Format("public inner not object"));
        }
        Ok(inner)
    }

    fn seal_message(
        &self,
        role: &str,
        from_id: &str,
        to_id: &str,
        msg: &RemoteMessage,
    ) -> Result<Value> {
        self.seal(
            role,
            "msg",
            from_id,
            to_id,
            &obj(vec![(
                "messageBase64",
                Value::str(base64_encode(&msg.encode()?)),
            )]),
        )
    }
}

fn inner_message(inner: &Value) -> Result<RemoteMessage> {
    let b64 = inner
        .get("messageBase64")
        .and_then(|v| v.as_str())
        .ok_or(Error::Arg("public inner missing messageBase64"))?;
    RemoteMessage::decode(&base64_decode(b64)?)
}

fn random_array<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    if llcrypto::random_bytes(&mut out) {
        Ok(out)
    } else {
        Err(Error::Io("random source failed".into()))
    }
}

// ------------------------------------------------------------ 被控侧

struct HostHandshake {
    from_device_id: String,
    codec: SecureCodec,
    transcript: [u8; 32],
    deadline_ms: i64,
}

/// 被控端公网远控状态机:发码 → 握手 → 验证码校验 →
/// 待授权(弹窗/纯验证码)→ 会话(键鼠通道)→ 结束。
/// 同时至多一个握手/待授权/会话,其余拨号回 busy。
pub struct PublicHost {
    identity: Identity,
    public_id: DeviceId,
    host: RemoteHost,
    require_click_confirm: bool,
    code: Option<OneTimeCode>,
    limiter: AttemptLimiter,
    audit: Vec<AuditEvent>,
    handshake: Option<HostHandshake>,
    channel: Option<Channel>,
    /// 已配对远控占用中(上层同步),公网拨号回 busy,
    /// 防双会话同时控制同一台机器。
    external_busy: bool,
    session_from: Option<String>,
}

impl PublicHost {
    pub fn new(
        identity: Identity,
        host_config: HostConfig,
        require_click_confirm: bool,
    ) -> Result<PublicHost> {
        let public_id = DeviceId::from_fingerprint(&identity.fingerprint)?;
        if host_config.fingerprint != identity.fingerprint {
            return Err(Error::Arg("public host config fingerprint mismatch"));
        }
        let host = RemoteHost::new(host_config, Box::new(HashSet::new()))?;
        Ok(PublicHost {
            identity,
            public_id,
            host,
            require_click_confirm,
            code: None,
            limiter: AttemptLimiter::new_default(),
            audit: Vec::new(),
            handshake: None,
            channel: None,
            external_busy: false,
            session_from: None,
        })
    }

    pub fn public_id(&self) -> DeviceId {
        self.public_id
    }

    pub fn require_click_confirm(&self) -> bool {
        self.require_click_confirm
    }

    /// 切换双因子/纯验证码(只影响之后的申请;纯验证码
    /// 模式 UI 必须明示风险)。
    pub fn set_require_click_confirm(&mut self, require: bool) {
        self.require_click_confirm = require;
    }

    pub fn set_external_busy(&mut self, busy: bool) {
        self.external_busy = busy;
    }

    pub fn update_host_config(&mut self, config: HostConfig) -> Result<()> {
        self.host.update_config(config)
    }

    /// 发行新验证码(旧码立即失效),返回 (展示码, 过期
    /// 时刻)。熵走系统 CSPRNG。
    pub fn issue_code(&mut self, now_ms: i64) -> Result<(String, i64)> {
        let entropy = random_array::<32>()?;
        let code = OneTimeCode::generate(self.public_id, &entropy, now_ms);
        let display = code.display();
        let expires = code.expires_ms();
        self.code = Some(code);
        self.audit.push(AuditEvent::CodeIssued {
            device_id: self.public_id.wire(),
            at_ms: now_ms,
        });
        Ok((display, expires))
    }

    /// 撤销验证码(关公网模式/手动刷新前),进行中握手
    /// 一并作废;已建立会话不受影响(用 end 断开)。
    pub fn revoke_code(&mut self) {
        self.code = None;
        self.handshake = None;
    }

    pub fn has_code(&self) -> bool {
        self.code.is_some()
    }

    pub fn code_expires_ms(&self) -> Option<i64> {
        self.code.as_ref().map(|c| c.expires_ms())
    }

    pub fn pending_request(&self) -> Option<PendingRequest> {
        self.host.pending_request()
    }

    pub fn session_info(&self) -> Option<SessionInfo> {
        self.host.session_info()
    }

    pub fn audit(&self) -> &[AuditEvent] {
        &self.audit
    }

    fn busy(&self) -> bool {
        self.external_busy
            || self.handshake.is_some()
            || self.channel.is_some()
            || self.host.pending_request().is_some()
            || self.host.session_info().is_some()
    }

    fn reject_plain(&self, to: &str, reason: &str) -> OutSignal {
        OutSignal {
            to: to.to_string(),
            payload: make_payload("host", "reject", vec![("reason", Value::str(reason))]),
        }
    }

    /// 入站公网信令(from 为 rendezvous 认证过的
    /// deviceId,不可伪造)。
    pub fn on_signal(&mut self, from: &str, payload: &Value, now_ms: i64) -> PublicOutcome {
        if !is_public_signal(payload)
            || payload.get("role").and_then(|v| v.as_str()) != Some("controller")
        {
            return PublicOutcome::dropped("not a controller public signal");
        }
        match payload.get("phase").and_then(|v| v.as_str()) {
            Some("hello") => self.on_hello(from, payload, now_ms),
            Some("auth") => self.on_auth(from, payload, now_ms),
            Some("msg") => self.on_msg(from, payload, now_ms),
            Some("bye") => self.on_bye(from, now_ms),
            _ => PublicOutcome::dropped("unknown public phase"),
        }
    }

    fn on_hello(&mut self, from: &str, payload: &Value, now_ms: i64) -> PublicOutcome {
        // 先限速再做任何密码学,防 ID 枚举/握手洪泛烧 CPU。
        if !self.limiter.allow(from, now_ms) {
            self.audit.push(AuditEvent::RateLimited {
                from: from.to_string(),
                at_ms: now_ms,
            });
            return PublicOutcome {
                send: vec![self.reject_plain(from, "rate_limited")],
                events: vec![PublicEvent::HostRateLimited {
                    from: from.to_string(),
                }],
            };
        }
        if self.code.is_none() {
            return PublicOutcome {
                send: vec![self.reject_plain(from, "code_not_issued")],
                events: Vec::new(),
            };
        }
        if self.busy() {
            return PublicOutcome {
                send: vec![self.reject_plain(from, "busy")],
                events: Vec::new(),
            };
        }
        let parsed = (|| -> Result<([u8; 65], Vec<u8>)> {
            let eph = base64_decode(
                payload
                    .get("ephemeralPubBase64")
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Arg("hello missing ephemeralPubBase64"))?,
            )?;
            let eph: [u8; 65] = eph
                .try_into()
                .map_err(|_| Error::Arg("ephemeral pub must be 65 bytes"))?;
            if !llcrypto::p256_is_valid_public(&eph) {
                return Err(Error::Arg("ephemeral pub invalid"));
            }
            let nonce = base64_decode(
                payload
                    .get("nonceBase64")
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Arg("hello missing nonceBase64"))?,
            )?;
            if nonce.len() != 16 {
                return Err(Error::Arg("nonce must be 16 bytes"));
            }
            Ok((eph, nonce))
        })();
        let (eph_controller, nonce_controller) = match parsed {
            Ok(v) => v,
            Err(_) => return PublicOutcome::dropped("malformed hello"),
        };
        let Ok((eph_priv, eph_host)) =
            llcrypto::p256_generate_keypair().ok_or(Error::Io("random source failed".into()))
        else {
            return PublicOutcome {
                send: vec![self.reject_plain(from, "protocol_error")],
                events: Vec::new(),
            };
        };
        let nonce_host = match random_array::<16>() {
            Ok(n) => n,
            Err(_) => {
                return PublicOutcome {
                    send: vec![self.reject_plain(from, "protocol_error")],
                    events: Vec::new(),
                }
            }
        };
        let Some(shared) = llcrypto::p256_ecdh(&eph_priv, &eph_controller) else {
            return PublicOutcome::dropped("ecdh failed");
        };
        let transcript = transcript_hash(
            &self.public_id,
            from,
            &eph_controller,
            &eph_host,
            &nonce_controller,
            &nonce_host,
        );
        let Ok(signature) = self.identity.sign_message(&transcript) else {
            return PublicOutcome {
                send: vec![self.reject_plain(from, "protocol_error")],
                events: Vec::new(),
            };
        };
        self.handshake = Some(HostHandshake {
            from_device_id: from.to_string(),
            codec: session_codec(&shared, &transcript),
            transcript,
            deadline_ms: now_ms.saturating_add(HANDSHAKE_TIMEOUT_MS),
        });
        PublicOutcome {
            send: vec![OutSignal {
                to: from.to_string(),
                payload: make_payload(
                    "host",
                    "challenge",
                    vec![
                        ("certPem", Value::str(self.identity.cert_pem.clone())),
                        ("fingerprint", Value::str(self.identity.fingerprint.clone())),
                        ("ephemeralPubBase64", Value::str(base64_encode(&eph_host))),
                        ("nonceBase64", Value::str(base64_encode(&nonce_host))),
                        ("signatureBase64", Value::str(base64_encode(&signature))),
                    ],
                ),
            }],
            events: Vec::new(),
        }
    }

    fn on_auth(&mut self, from: &str, payload: &Value, now_ms: i64) -> PublicOutcome {
        let Some(handshake) = self.handshake.take() else {
            return PublicOutcome::dropped("auth without handshake");
        };
        if handshake.from_device_id != from || now_ms > handshake.deadline_ms {
            return PublicOutcome::dropped("auth handshake mismatch or expired");
        }
        // 先验主控身份(证书指纹+transcript 签名+deviceId
        // 绑定),身份不过不计验证码尝试,防垃圾帧烧码。
        let channel = Channel {
            peer_device_id: from.to_string(),
            peer_fingerprint: String::new(),
            codec: handshake.codec.clone(),
            transcript: handshake.transcript,
        };
        let verified = (|| -> Result<(String, RemoteMessage, [u8; 32])> {
            let inner = channel.open(payload, from, &self.public_id.wire())?;
            let cert_pem = inner
                .get("certPem")
                .and_then(|v| v.as_str())
                .ok_or(Error::Arg("auth missing certPem"))?;
            let fingerprint = fingerprint_of_cert_pem(cert_pem)?;
            if inner.get("deviceId").and_then(|v| v.as_str()) != Some(from) {
                return Err(Error::Arg("auth deviceId mismatch"));
            }
            let signature = base64_decode(
                inner
                    .get("signatureBase64")
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Arg("auth missing signatureBase64"))?,
            )?;
            let cert_der = crate::identity::der_of_cert_pem(cert_pem)?;
            if !Identity::verify_with_cert_der(&cert_der, &handshake.transcript, &signature) {
                return Err(Error::Auth);
            }
            let proof_hex = inner
                .get("codeProofHex")
                .and_then(|v| v.as_str())
                .ok_or(Error::Arg("auth missing codeProofHex"))?;
            let proof: [u8; 32] = hex_decode(proof_hex)?
                .try_into()
                .map_err(|_| Error::Arg("code proof must be 32 bytes"))?;
            let msg = inner_message(&inner)?;
            match &msg {
                RemoteMessage::Request(req)
                    if req.controller_fingerprint == fingerprint
                        && req.mode == RequestMode::Interactive => {}
                _ => return Err(Error::Arg("auth request mismatch")),
            }
            Ok((fingerprint, msg, proof))
        })();
        let (fingerprint, msg, proof) = match verified {
            Ok(v) => v,
            Err(_) => return PublicOutcome::dropped("auth identity verification failed"),
        };
        let Some(code) = self.code.as_mut() else {
            return PublicOutcome {
                send: vec![self.reject_plain(from, "code_not_issued")],
                events: Vec::new(),
            };
        };
        let verdict = code.verify_challenge_proof(&proof, &handshake.transcript, now_ms);
        let channel = Channel {
            peer_fingerprint: fingerprint.clone(),
            ..channel
        };
        if verdict != CodeVerdict::Ok {
            self.audit.push(AuditEvent::AttemptRejected {
                from: fingerprint.clone(),
                verdict,
                at_ms: now_ms,
            });
            let mut out = PublicOutcome {
                send: Vec::new(),
                events: vec![PublicEvent::HostCodeRejected {
                    from: fingerprint,
                    verdict,
                }],
            };
            if let Ok(p) = channel.seal(
                "host",
                "auth_result",
                &self.public_id.wire(),
                from,
                &obj(vec![
                    ("ok", Value::Bool(false)),
                    ("verdict", Value::str(verdict.as_str())),
                ]),
            ) {
                out.send.push(OutSignal {
                    to: from.to_string(),
                    payload: p,
                });
            }
            // 握手作废:每次猜码都要重新 hello,叠加限速与
            // 验证码锁定,在线爆破面收敛到分钟级个位数。
            return out;
        }
        // 验证码通过:临时授权进 remote.rs 门控,申请走
        // 弹窗确认(或纯验证码直接 accept)。
        self.host.authorize_public_peer(&fingerprint);
        self.channel = Some(channel);
        self.session_from = Some(fingerprint.clone());
        let mut out = PublicOutcome::default();
        if let Some(ch) = &self.channel {
            if let Ok(p) = ch.seal(
                "host",
                "auth_result",
                &self.public_id.wire(),
                from,
                &obj(vec![
                    ("ok", Value::Bool(true)),
                    ("pendingConfirm", Value::Bool(self.require_click_confirm)),
                ]),
            ) {
                out.send.push(OutSignal {
                    to: from.to_string(),
                    payload: p,
                });
            }
        }
        let host_out = self.host.on_message(&fingerprint, msg, now_ms);
        self.absorb_host_outcome(host_out, from, now_ms, &mut out);
        if self.require_click_confirm {
            // 待授权事件已由 absorb 转 HostRequested。
        } else if self.host.pending_request().is_some() {
            match self.host.accept(now_ms) {
                Ok(accept_out) => self.absorb_host_outcome(accept_out, from, now_ms, &mut out),
                Err(_) => {}
            }
        }
        out
    }

    fn on_msg(&mut self, from: &str, payload: &Value, now_ms: i64) -> PublicOutcome {
        let Some(channel) = &self.channel else {
            return PublicOutcome::dropped("msg without channel");
        };
        if channel.peer_device_id != from {
            return PublicOutcome::dropped("msg from unexpected peer");
        }
        let peer_fp = channel.peer_fingerprint.clone();
        let msg = match channel
            .open(payload, from, &self.public_id.wire())
            .and_then(|inner| inner_message(&inner))
        {
            Ok(m) => m,
            Err(_) => return PublicOutcome::dropped("msg decrypt/decode failed"),
        };
        let host_out = self.host.on_message(&peer_fp, msg, now_ms);
        let mut out = PublicOutcome::default();
        self.absorb_host_outcome(host_out, from, now_ms, &mut out);
        out
    }

    fn on_bye(&mut self, from: &str, now_ms: i64) -> PublicOutcome {
        // bye 只认握手/通道对端本人(rendezvous from 已认证)。
        if self
            .handshake
            .as_ref()
            .map(|h| h.from_device_id == from)
            .unwrap_or(false)
        {
            self.handshake = None;
            return PublicOutcome::default();
        }
        if self
            .channel
            .as_ref()
            .map(|c| c.peer_device_id == from)
            .unwrap_or(false)
        {
            let host_out = self.host.revoke_all(now_ms);
            let mut out = PublicOutcome::default();
            self.absorb_host_outcome(host_out, from, now_ms, &mut out);
            self.cleanup_channel(now_ms);
            return out;
        }
        PublicOutcome::dropped("bye from unknown peer")
    }

    /// 把 remote.rs 被控产出加密回主控并转事件;会话/
    /// 申请终结时回收通道与临时授权、记审计。
    fn absorb_host_outcome(
        &mut self,
        host_out: crate::remote::HostOutcome,
        to: &str,
        now_ms: i64,
        out: &mut PublicOutcome,
    ) {
        let mut terminal = false;
        let mut started = false;
        for event in host_out.events {
            match event {
                HostEvent::RequestReceived(pending) => {
                    out.events.push(PublicEvent::HostRequested {
                        pending,
                        from_device_id: to.to_string(),
                        click_required: self.require_click_confirm,
                    });
                }
                HostEvent::SessionStarted(info) => {
                    started = true;
                    out.events
                        .push(PublicEvent::Host(HostEvent::SessionStarted(info)));
                }
                other => {
                    if matches!(
                        other,
                        HostEvent::SessionEnded { .. }
                            | HostEvent::RequestRejected { .. }
                            | HostEvent::RequestExpired { .. }
                            | HostEvent::RequestCancelled { .. }
                    ) {
                        terminal = true;
                    }
                    out.events.push(PublicEvent::Host(other));
                }
            }
        }
        if started {
            if let Some(from_fp) = &self.session_from {
                self.audit.push(AuditEvent::SessionAccepted {
                    from: from_fp.clone(),
                    click_confirmed: self.require_click_confirm,
                    at_ms: now_ms,
                });
            }
        }
        if let Some(channel) = &self.channel {
            for msg in &host_out.send {
                if let Ok(p) = channel.seal_message("host", &self.public_id.wire(), to, msg) {
                    out.send.push(OutSignal {
                        to: to.to_string(),
                        payload: p,
                    });
                }
            }
        }
        if terminal {
            self.cleanup_channel(now_ms);
        }
    }

    fn cleanup_channel(&mut self, now_ms: i64) {
        if let Some(channel) = self.channel.take() {
            self.host.revoke_public_peer(&channel.peer_fingerprint);
            if self.session_from.take().is_some() {
                self.audit.push(AuditEvent::SessionEnded {
                    from: channel.peer_fingerprint,
                    at_ms: now_ms,
                });
            }
        }
        self.handshake = None;
    }

    /// 被控用户弹窗确认/拒绝(accept 前上层可先
    /// update_host_config 收紧能力/权限)。
    pub fn respond(&mut self, accept: bool, now_ms: i64) -> Result<PublicOutcome> {
        let to = self
            .channel
            .as_ref()
            .map(|c| c.peer_device_id.clone())
            .ok_or(Error::Arg("no public request channel"))?;
        let host_out = if accept {
            self.host.accept(now_ms)?
        } else {
            self.host.reject(now_ms)?
        };
        let mut out = PublicOutcome::default();
        self.absorb_host_outcome(host_out, &to, now_ms, &mut out);
        Ok(out)
    }

    /// 被控一键断开/取消待授权(熔断)。
    pub fn end(&mut self, now_ms: i64) -> PublicOutcome {
        let mut out = PublicOutcome::default();
        if let Some(to) = self.channel.as_ref().map(|c| c.peer_device_id.clone()) {
            let host_out = self.host.revoke_all(now_ms);
            self.absorb_host_outcome(host_out, &to, now_ms, &mut out);
            self.cleanup_channel(now_ms);
        }
        self.handshake = None;
        out
    }

    /// 周期推进:握手过期作废、待授权/会话超时与
    /// KeepAlive(remote.rs tick)。
    pub fn tick(&mut self, now_ms: i64) -> PublicOutcome {
        if self
            .handshake
            .as_ref()
            .map(|h| now_ms > h.deadline_ms)
            .unwrap_or(false)
        {
            self.handshake = None;
        }
        let mut out = PublicOutcome::default();
        if let Some(to) = self.channel.as_ref().map(|c| c.peer_device_id.clone()) {
            let host_out = self.host.tick(now_ms);
            self.absorb_host_outcome(host_out, &to, now_ms, &mut out);
        }
        out
    }
}

// ------------------------------------------------------------ 主控侧

enum ControllerPhase {
    Dialing {
        eph_priv: [u8; 32],
        eph_pub: [u8; 65],
        nonce: [u8; 16],
        deadline_ms: i64,
    },
    /// auth 已发,等 auth_result/Accept/Reject;会话建立
    /// 后仍用同一通道,controller 状态机区分等待/活跃。
    Channel {
        channel: Channel,
        host_fingerprint: String,
    },
    Done,
}

/// 主控端公网远控状态机:拨 ID+验证码 → 验被控身份 →
/// 发证明与申请 → 等授权 → 键鼠通道。
pub struct PublicController {
    identity: Identity,
    target: DeviceId,
    code: String,
    options: RequestOptions,
    controller: RemoteController,
    phase: ControllerPhase,
}

impl PublicController {
    /// 发起拨号,返回状态机与 hello 信令(发往 target
    /// 别名)。验证码只留内存到 auth 发出即清除。
    pub fn dial(
        identity: Identity,
        target: DeviceId,
        code: &str,
        options: RequestOptions,
        now_ms: i64,
    ) -> Result<(PublicController, PublicOutcome)> {
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Arg("public code must be 6 digits"));
        }
        if DeviceId::from_fingerprint(&identity.fingerprint)? == target {
            return Err(Error::Arg("cannot remote-control self"));
        }
        let name = if identity.device_name.is_empty() {
            identity.device_id.clone()
        } else {
            identity.device_name.clone()
        };
        let controller =
            RemoteController::new(ControllerConfig::new(&identity.fingerprint, &name))?;
        let (eph_priv, eph_pub) =
            llcrypto::p256_generate_keypair().ok_or(Error::Io("random source failed".into()))?;
        let nonce = random_array::<16>()?;
        let outcome = PublicOutcome {
            send: vec![OutSignal {
                to: target.wire(),
                payload: make_payload(
                    "controller",
                    "hello",
                    vec![
                        ("ephemeralPubBase64", Value::str(base64_encode(&eph_pub))),
                        ("nonceBase64", Value::str(base64_encode(&nonce))),
                    ],
                ),
            }],
            events: Vec::new(),
        };
        Ok((
            PublicController {
                identity,
                target,
                code: code.to_string(),
                options,
                controller,
                phase: ControllerPhase::Dialing {
                    eph_priv,
                    eph_pub,
                    nonce,
                    deadline_ms: now_ms.saturating_add(HANDSHAKE_TIMEOUT_MS),
                },
            },
            outcome,
        ))
    }

    pub fn target(&self) -> DeviceId {
        self.target
    }

    pub fn is_done(&self) -> bool {
        matches!(self.phase, ControllerPhase::Done)
    }

    pub fn is_waiting(&self) -> bool {
        self.controller.is_waiting()
    }

    pub fn is_active(&self) -> bool {
        self.controller.is_active()
    }

    pub fn session_info(&self) -> Option<SessionInfo> {
        self.controller.session_info()
    }

    pub fn host_fingerprint(&self) -> Option<String> {
        match &self.phase {
            ControllerPhase::Channel {
                host_fingerprint, ..
            } => Some(host_fingerprint.clone()),
            _ => None,
        }
    }

    pub fn on_signal(&mut self, from: &str, payload: &Value, now_ms: i64) -> PublicOutcome {
        if !is_public_signal(payload)
            || payload.get("role").and_then(|v| v.as_str()) != Some("host")
            || from != self.target.wire()
        {
            return PublicOutcome::dropped("not a host public signal for target");
        }
        match payload.get("phase").and_then(|v| v.as_str()) {
            Some("reject") => {
                let reason = payload
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("rejected")
                    .to_string();
                self.phase = ControllerPhase::Done;
                self.code.clear();
                PublicOutcome {
                    send: Vec::new(),
                    events: vec![PublicEvent::ControllerRejected { reason }],
                }
            }
            Some("challenge") => self.on_challenge(payload, now_ms),
            Some("auth_result") => self.on_auth_result(payload, now_ms),
            Some("msg") => self.on_msg(payload, now_ms),
            _ => PublicOutcome::dropped("unknown public phase"),
        }
    }

    fn on_challenge(&mut self, payload: &Value, now_ms: i64) -> PublicOutcome {
        let ControllerPhase::Dialing {
            eph_priv,
            eph_pub,
            nonce,
            deadline_ms,
        } = &self.phase
        else {
            return PublicOutcome::dropped("challenge out of state");
        };
        if now_ms > *deadline_ms {
            self.phase = ControllerPhase::Done;
            self.code.clear();
            return PublicOutcome {
                send: Vec::new(),
                events: vec![PublicEvent::ControllerRejected {
                    reason: "handshake_timeout".to_string(),
                }],
            };
        }
        let (eph_priv, eph_pub, nonce) = (*eph_priv, *eph_pub, *nonce);
        // 先验被控身份再发任何证明材料:证书指纹必须派生
        // 出所拨 ID,且签名绑定本次临时公钥——抢注别名的
        // 冒领者在此被识破,验证码证明不外泄。
        let verified = (|| -> Result<(String, Channel)> {
            let cert_pem = payload
                .get("certPem")
                .and_then(|v| v.as_str())
                .ok_or(Error::Arg("challenge missing certPem"))?;
            let fingerprint = fingerprint_of_cert_pem(cert_pem)?;
            if DeviceId::from_fingerprint(&fingerprint)? != self.target {
                return Err(Error::Auth);
            }
            let eph_host: [u8; 65] = base64_decode(
                payload
                    .get("ephemeralPubBase64")
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Arg("challenge missing ephemeralPubBase64"))?,
            )?
            .try_into()
            .map_err(|_| Error::Arg("ephemeral pub must be 65 bytes"))?;
            if !llcrypto::p256_is_valid_public(&eph_host) {
                return Err(Error::Arg("ephemeral pub invalid"));
            }
            let nonce_host = base64_decode(
                payload
                    .get("nonceBase64")
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Arg("challenge missing nonceBase64"))?,
            )?;
            if nonce_host.len() != 16 {
                return Err(Error::Arg("nonce must be 16 bytes"));
            }
            let transcript = transcript_hash(
                &self.target,
                &self.identity.device_id,
                &eph_pub,
                &eph_host,
                &nonce,
                &nonce_host,
            );
            let signature = base64_decode(
                payload
                    .get("signatureBase64")
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Arg("challenge missing signatureBase64"))?,
            )?;
            let cert_der = crate::identity::der_of_cert_pem(cert_pem)?;
            if !Identity::verify_with_cert_der(&cert_der, &transcript, &signature) {
                return Err(Error::Auth);
            }
            let shared = llcrypto::p256_ecdh(&eph_priv, &eph_host).ok_or(Error::Key)?;
            Ok((
                fingerprint.clone(),
                Channel {
                    peer_device_id: self.target.wire(),
                    peer_fingerprint: fingerprint,
                    codec: session_codec(&shared, &transcript),
                    transcript,
                },
            ))
        })();
        let (host_fingerprint, channel) = match verified {
            Ok(v) => v,
            Err(_) => {
                self.phase = ControllerPhase::Done;
                self.code.clear();
                return PublicOutcome {
                    send: Vec::new(),
                    events: vec![PublicEvent::ControllerRejected {
                        reason: "host_identity_mismatch".to_string(),
                    }],
                };
            }
        };
        // 身份已验:生成 RemoteRequest 并连同验证码证明
        // 一起会话加密发出。
        let request_out =
            match self
                .controller
                .request(&host_fingerprint, self.options.clone(), now_ms)
            {
                Ok(o) => o,
                Err(e) => {
                    self.phase = ControllerPhase::Done;
                    self.code.clear();
                    return PublicOutcome {
                        send: Vec::new(),
                        events: vec![PublicEvent::ControllerRejected {
                            reason: format!("request_failed: {e}"),
                        }],
                    };
                }
            };
        let mut out = PublicOutcome::default();
        out.events.push(PublicEvent::ControllerHostVerified {
            fingerprint: host_fingerprint.clone(),
            safety_code: crate::remote::safety_code(&self.identity.fingerprint, &host_fingerprint),
        });
        for event in request_out.events {
            out.events.push(PublicEvent::Controller(event));
        }
        let proof = OneTimeCode::challenge_proof(&self.target, &self.code, &channel.transcript);
        self.code.clear();
        let Ok(signature) = self.identity.sign_message(&channel.transcript) else {
            self.phase = ControllerPhase::Done;
            return PublicOutcome {
                send: Vec::new(),
                events: vec![PublicEvent::ControllerRejected {
                    reason: "signing_failed".to_string(),
                }],
            };
        };
        let name = if self.identity.device_name.is_empty() {
            self.identity.device_id.clone()
        } else {
            self.identity.device_name.clone()
        };
        for msg in &request_out.send {
            let inner = obj(vec![
                ("certPem", Value::str(self.identity.cert_pem.clone())),
                ("name", Value::str(name.clone())),
                ("deviceId", Value::str(self.identity.device_id.clone())),
                ("codeProofHex", Value::str(hex_encode(&proof))),
                ("signatureBase64", Value::str(base64_encode(&signature))),
                (
                    "messageBase64",
                    Value::str(base64_encode(&msg.encode().unwrap_or_default())),
                ),
            ]);
            if let Ok(p) = channel.seal(
                "controller",
                "auth",
                &self.identity.device_id,
                &self.target.wire(),
                &inner,
            ) {
                out.send.push(OutSignal {
                    to: self.target.wire(),
                    payload: p,
                });
            }
        }
        self.phase = ControllerPhase::Channel {
            channel,
            host_fingerprint,
        };
        out
    }

    fn on_auth_result(&mut self, payload: &Value, _now_ms: i64) -> PublicOutcome {
        let ControllerPhase::Channel { channel, .. } = &self.phase else {
            return PublicOutcome::dropped("auth_result out of state");
        };
        let inner = match channel.open(payload, &self.target.wire(), &self.identity.device_id) {
            Ok(v) => v,
            Err(_) => return PublicOutcome::dropped("auth_result decrypt failed"),
        };
        if matches!(inner.get("ok"), Some(Value::Bool(true))) {
            // 验证码已通过,等 Accept/Reject msg;pendingConfirm
            // 由 UI 据 ControllerHostVerified 后的等待态展示。
            return PublicOutcome::default();
        }
        let verdict = inner
            .get("verdict")
            .and_then(|v| v.as_str())
            .unwrap_or("wrong_code")
            .to_string();
        // 本地取消申请状态(被控已作废握手,不再发 End)。
        let _ = self.controller.end(_now_ms);
        self.phase = ControllerPhase::Done;
        PublicOutcome {
            send: Vec::new(),
            events: vec![PublicEvent::ControllerCodeRejected { verdict }],
        }
    }

    fn on_msg(&mut self, payload: &Value, now_ms: i64) -> PublicOutcome {
        let ControllerPhase::Channel {
            channel,
            host_fingerprint,
        } = &self.phase
        else {
            return PublicOutcome::dropped("msg out of state");
        };
        let host_fp = host_fingerprint.clone();
        let msg = match channel
            .open(payload, &self.target.wire(), &self.identity.device_id)
            .and_then(|inner| inner_message(&inner))
        {
            Ok(m) => m,
            Err(_) => return PublicOutcome::dropped("msg decrypt/decode failed"),
        };
        let ctrl_out = self.controller.on_message(&host_fp, msg, now_ms);
        let mut out = PublicOutcome::default();
        let mut terminal = false;
        for event in ctrl_out.events {
            if matches!(
                event,
                ControllerEvent::SessionEnded { .. }
                    | ControllerEvent::RequestRejected { .. }
                    | ControllerEvent::RequestTimedOut { .. }
                    | ControllerEvent::RequestCancelled { .. }
            ) {
                terminal = true;
            }
            out.events.push(PublicEvent::Controller(event));
        }
        if let ControllerPhase::Channel { channel, .. } = &self.phase {
            for msg in &ctrl_out.send {
                if let Ok(p) = channel.seal_message(
                    "controller",
                    &self.identity.device_id,
                    &self.target.wire(),
                    msg,
                ) {
                    out.send.push(OutSignal {
                        to: self.target.wire(),
                        payload: p,
                    });
                }
            }
        }
        if terminal {
            self.phase = ControllerPhase::Done;
        }
        out
    }

    /// 发送键鼠输入(未授权/ViewOnly/权限未授予由
    /// remote.rs 状态机报错,零字节上线)。
    pub fn send_input(&mut self, event: InputEvent, now_ms: i64) -> Result<PublicOutcome> {
        let ctrl_out = self.controller.send_input(event, now_ms)?;
        Ok(self.seal_controller_out(ctrl_out))
    }

    pub fn flush_input(&mut self, now_ms: i64) -> PublicOutcome {
        let ctrl_out = self.controller.flush_input(now_ms);
        self.seal_controller_out(ctrl_out)
    }

    fn seal_controller_out(&mut self, ctrl_out: crate::remote::ControllerOutcome) -> PublicOutcome {
        let mut out = PublicOutcome::default();
        for event in ctrl_out.events {
            out.events.push(PublicEvent::Controller(event));
        }
        if let ControllerPhase::Channel { channel, .. } = &self.phase {
            for msg in &ctrl_out.send {
                if let Ok(p) = channel.seal_message(
                    "controller",
                    &self.identity.device_id,
                    &self.target.wire(),
                    msg,
                ) {
                    out.send.push(OutSignal {
                        to: self.target.wire(),
                        payload: p,
                    });
                }
            }
        }
        out
    }

    /// 主控取消申请/断开会话。
    pub fn end(&mut self, now_ms: i64) -> PublicOutcome {
        let mut out = PublicOutcome::default();
        match &self.phase {
            ControllerPhase::Dialing { .. } => {
                // 通知被控作废握手(bye 只认本人 from)。
                out.send.push(OutSignal {
                    to: self.target.wire(),
                    payload: make_payload("controller", "bye", Vec::new()),
                });
            }
            ControllerPhase::Channel { .. } => {
                let ctrl_out = self.controller.end(now_ms);
                out = self.seal_controller_out(ctrl_out);
            }
            ControllerPhase::Done => {}
        }
        self.code.clear();
        self.phase = ControllerPhase::Done;
        out
    }

    /// 周期推进:拨号握手超时、申请超时、KeepAlive、
    /// 移动合并冲刷。
    pub fn tick(&mut self, now_ms: i64) -> PublicOutcome {
        if let ControllerPhase::Dialing { deadline_ms, .. } = &self.phase {
            if now_ms > *deadline_ms {
                self.phase = ControllerPhase::Done;
                self.code.clear();
                return PublicOutcome {
                    send: Vec::new(),
                    events: vec![PublicEvent::ControllerRejected {
                        reason: "handshake_timeout".to_string(),
                    }],
                };
            }
            return PublicOutcome::default();
        }
        if matches!(self.phase, ControllerPhase::Done) {
            return PublicOutcome::default();
        }
        let ctrl_out = self.controller.tick(now_ms);
        let terminal = ctrl_out.events.iter().any(|e| {
            matches!(
                e,
                ControllerEvent::SessionEnded { .. } | ControllerEvent::RequestTimedOut { .. }
            )
        });
        let out = self.seal_controller_out(ctrl_out);
        if terminal {
            self.phase = ControllerPhase::Done;
        }
        out
    }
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
            assert_eq!(
                code3.verify_proof(&wrong, 2_000 + i as i64),
                CodeVerdict::Wrong
            );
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

    // ---- 真流程(sans-IO 双状态机直连,信令按 rendezvous
    // from 语义投递:主控 from=主 deviceId,被控 from=9 位别名)

    use crate::remote::{Capability, Permissions};

    fn test_identity(tag: &str) -> Identity {
        let dir = std::env::temp_dir().join(format!(
            "llcore-public-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Identity::load_or_create(&dir, Some(tag), Some("test")).unwrap()
    }

    fn make_host(identity: &Identity, click: bool) -> PublicHost {
        let mut cfg = HostConfig::new(
            &identity.fingerprint,
            &identity.device_name,
            Capability::FullControl,
        );
        cfg.allowed_permissions = Permissions::ANNOTATE | Permissions::CLIPBOARD_TO_HOST;
        PublicHost::new(identity.clone(), cfg, click).unwrap()
    }

    fn dial(
        ctrl: &Identity,
        target: DeviceId,
        code: &str,
        now: i64,
    ) -> (PublicController, PublicOutcome) {
        PublicController::dial(
            ctrl.clone(),
            target,
            code,
            RequestOptions::interactive(
                Capability::FullControl,
                Permissions::ANNOTATE | Permissions::CLIPBOARD_TO_HOST,
            ),
            now,
        )
        .unwrap()
    }

    /// 把一轮产出的信令在双端间投递至静默,收集全部事件。
    fn pump(
        host: &mut PublicHost,
        ctrl: &mut PublicController,
        ctrl_id: &str,
        initial: PublicOutcome,
        now: i64,
    ) -> Vec<PublicEvent> {
        let host_wire = host.public_id().wire();
        let mut events = initial.events;
        let mut queue: std::collections::VecDeque<OutSignal> = initial.send.into();
        let mut guard = 0;
        while let Some(sig) = queue.pop_front() {
            guard += 1;
            assert!(guard < 64, "signal loop");
            let out = if sig.to == host_wire {
                host.on_signal(ctrl_id, &sig.payload, now)
            } else {
                assert_eq!(sig.to, ctrl_id);
                ctrl.on_signal(&host_wire, &sig.payload, now)
            };
            events.extend(out.events);
            queue.extend(out.send);
        }
        events
    }

    fn has_host_requested(events: &[PublicEvent]) -> bool {
        events
            .iter()
            .any(|e| matches!(e, PublicEvent::HostRequested { .. }))
    }

    #[test]
    fn full_flow_click_confirm_input_end_and_code_single_use() {
        let host_id = test_identity("host-full");
        let ctrl_id = test_identity("ctrl-full");
        let mut host = make_host(&host_id, true);
        let (code, _) = host.issue_code(1_000).unwrap();
        let target = host.public_id();
        let (mut ctrl, out) = dial(&ctrl_id, target, &code, 2_000);
        let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, out, 2_100);
        // 身份已验 + 申请进待授权,未确认前无会话、输入发不出。
        assert!(events
            .iter()
            .any(|e| matches!(e, PublicEvent::ControllerHostVerified { .. })));
        assert!(has_host_requested(&events));
        assert!(host.session_info().is_none() && !ctrl.is_active());
        assert!(ctrl
            .send_input(
                InputEvent::MouseButton {
                    display_id: 0,
                    x: 500_000,
                    y: 250_000,
                    button: crate::remote::MouseButton::Left,
                    pressed: true,
                    click_count: 1,
                },
                2_200,
            )
            .is_err());
        // 被控点确认 → Accept → 双端会话建立。
        let respond = host.respond(true, 2_300).unwrap();
        let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, respond, 2_400);
        assert!(events.iter().any(|e| matches!(
            e,
            PublicEvent::Controller(ControllerEvent::SessionStarted { .. })
        )));
        assert!(host.session_info().is_some() && ctrl.is_active());
        assert!(host.audit().iter().any(|a| matches!(
            a,
            AuditEvent::SessionAccepted {
                click_confirmed: true,
                ..
            }
        )));
        // 键鼠通道:主控输入经加密通道达被控注入事件。
        let input = ctrl
            .send_input(
                InputEvent::Key {
                    code: (0x07 << 16) | 0x04,
                    pressed: true,
                    modifiers: crate::remote::Modifiers::NONE,
                },
                2_500,
            )
            .unwrap();
        assert_eq!(input.send.len(), 1);
        // 线上载荷不含明文键码/验证码。
        let wire_text = input.send[0].payload.to_json();
        assert!(!wire_text.contains(&code));
        let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, input, 2_600);
        assert!(events.iter().any(|e| matches!(
            e,
            PublicEvent::Host(HostEvent::Input(InputEvent::Key { .. }))
        )));
        // 主控断开 → 被控会话结束、临时授权撤销。
        let end = ctrl.end(2_700);
        let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, end, 2_800);
        assert!(events
            .iter()
            .any(|e| matches!(e, PublicEvent::Host(HostEvent::SessionEnded { .. }))));
        assert!(host.session_info().is_none());
        // 同一验证码重放:已消费,拒绝 code_used。
        let (mut ctrl2, out) = dial(&ctrl_id, target, &code, 40_000);
        let events = pump(&mut host, &mut ctrl2, &ctrl_id.device_id, out, 40_100);
        assert!(
            events.iter().any(|e| matches!(
                e,
                PublicEvent::ControllerCodeRejected { verdict } if verdict == "code_used"
            )),
            "events: {events:?}"
        );
    }

    #[test]
    fn wrong_code_attempts_lock_then_correct_also_rejected() {
        let host_id = test_identity("host-lock");
        let ctrl_id = test_identity("ctrl-lock");
        let mut host = make_host(&host_id, true);
        let (code, _) = host.issue_code(0).unwrap();
        let wrong = if code == "000000" { "111111" } else { "000000" };
        let target = host.public_id();
        // 每 31s 一次避开来源限速,单测验证码锁定计数。
        for i in 0..CODE_MAX_ATTEMPTS {
            let now = 1_000 + i as i64 * 31_000;
            let (mut ctrl, out) = dial(&ctrl_id, target, wrong, now);
            let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, out, now + 100);
            let expect = if i + 1 >= CODE_MAX_ATTEMPTS {
                "code_locked"
            } else {
                "wrong_code"
            };
            assert!(
                events.iter().any(|e| matches!(
                    e,
                    PublicEvent::ControllerCodeRejected { verdict } if verdict == expect
                )),
                "attempt {i} events: {events:?}"
            );
            assert!(host.pending_request().is_none());
        }
        // 锁定冷却内正确码也拒。
        let now = 1_000 + CODE_MAX_ATTEMPTS as i64 * 31_000;
        let (mut ctrl, out) = dial(&ctrl_id, target, &code, now);
        let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, out, now + 100);
        assert!(
            events.iter().any(|e| matches!(
                e,
                PublicEvent::ControllerCodeRejected { verdict } if verdict == "code_locked"
            )),
            "events: {events:?}"
        );
        assert_eq!(
            host.audit()
                .iter()
                .filter(|a| matches!(a, AuditEvent::AttemptRejected { .. }))
                .count(),
            (CODE_MAX_ATTEMPTS + 1) as usize
        );
    }

    #[test]
    fn expired_code_rejected() {
        let host_id = test_identity("host-exp");
        let ctrl_id = test_identity("ctrl-exp");
        let mut host = make_host(&host_id, true);
        let (code, expires) = host.issue_code(0).unwrap();
        let (mut ctrl, out) = dial(&ctrl_id, host.public_id(), &code, expires + 1_000);
        let events = pump(
            &mut host,
            &mut ctrl,
            &ctrl_id.device_id,
            out,
            expires + 1_100,
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                PublicEvent::ControllerCodeRejected { verdict } if verdict == "code_expired"
            )),
            "events: {events:?}"
        );
    }

    #[test]
    fn squatter_alias_identity_mismatch_no_proof_leaked() {
        // 抢注者注册了受害者 9 位别名:challenge 证书指纹
        // 派生不出所拨 ID,主控在发验证码证明前断开。
        let victim_id = test_identity("victim");
        let squatter_id = test_identity("squatter");
        let ctrl_id = test_identity("ctrl-squat");
        let victim_target = DeviceId::from_fingerprint(&victim_id.fingerprint).unwrap();
        let mut squatter = make_host(&squatter_id, false);
        let (_code, _) = squatter.issue_code(0).unwrap();
        let (mut ctrl, out) = dial(&ctrl_id, victim_target, "123456", 1_000);
        // hello 被中继投给抢注者别名连接。
        let challenge = squatter.on_signal(&ctrl_id.device_id, &out.send[0].payload, 1_100);
        assert_eq!(challenge.send.len(), 1);
        let verdict = ctrl.on_signal(&victim_target.wire(), &challenge.send[0].payload, 1_200);
        assert!(
            verdict.send.is_empty(),
            "proof must not leak: {:?}",
            verdict.send
        );
        assert!(verdict.events.iter().any(|e| matches!(
            e,
            PublicEvent::ControllerRejected { reason } if reason == "host_identity_mismatch"
        )));
    }

    #[test]
    fn pure_code_mode_auto_accepts_and_audits() {
        let host_id = test_identity("host-pure");
        let ctrl_id = test_identity("ctrl-pure");
        let mut host = make_host(&host_id, false);
        let (code, _) = host.issue_code(0).unwrap();
        let (mut ctrl, out) = dial(&ctrl_id, host.public_id(), &code, 1_000);
        let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, out, 1_100);
        assert!(
            ctrl.is_active() && host.session_info().is_some(),
            "events: {events:?}"
        );
        assert!(host.audit().iter().any(|a| matches!(
            a,
            AuditEvent::SessionAccepted {
                click_confirmed: false,
                ..
            }
        )));
        let end = host.end(2_000);
        let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, end, 2_100);
        assert!(events.iter().any(|e| matches!(
            e,
            PublicEvent::Controller(ControllerEvent::SessionEnded { .. })
        )));
        assert!(!ctrl.is_active());
    }

    #[test]
    fn no_code_issued_and_rate_limit_reject() {
        let host_id = test_identity("host-nocode");
        let ctrl_id = test_identity("ctrl-nocode");
        let mut host = make_host(&host_id, true);
        let (mut ctrl, out) = dial(&ctrl_id, host.public_id(), "123456", 0);
        let events = pump(&mut host, &mut ctrl, &ctrl_id.device_id, out, 100);
        assert!(events.iter().any(|e| matches!(
            e,
            PublicEvent::ControllerRejected { reason } if reason == "code_not_issued"
        )));
        // 同来源突发 hello 超限速:第 6 次 rate_limited。
        let (_code, _) = host.issue_code(200).unwrap();
        let mut last_reason = String::new();
        for i in 0..6 {
            let (mut c, out) = dial(&ctrl_id, host.public_id(), "123456", 300 + i);
            // 只投 hello 看被控回应,不完成握手;每次 bye 清理。
            let resp = host.on_signal(&ctrl_id.device_id, &out.send[0].payload, 300 + i);
            if let Some(sig) = resp.send.first() {
                if let Some(r) = sig.payload.get("reason").and_then(|v| v.as_str()) {
                    last_reason = r.to_string();
                }
            }
            let bye = c.end(400 + i);
            for sig in bye.send {
                let _ = host.on_signal(&ctrl_id.device_id, &sig.payload, 400 + i);
            }
        }
        assert_eq!(last_reason, "rate_limited");
        assert!(host
            .audit()
            .iter()
            .any(|a| matches!(a, AuditEvent::RateLimited { .. })));
    }
}
