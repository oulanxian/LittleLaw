//! 设备身份:X.509 自签证书 / SEC1 私钥 / identity 三文件。
//!
//! 设备身份格式。新建身份使用定长 P-256 私钥，旧版 Rust 身份仍可读取。
//! - 证书 v3,serial = 毫秒时间戳,签名算法 ecdsa-with-SHA256 且
//!   AlgorithmIdentifier 带 NULL 参数(TBS 内与外层两处);
//! - issuer = subject,RDN 顺序 CN(deviceId)/O(LittleLaw)/
//!   OU(LittleLaw Device),均为 PrintableString;
//! - UTCTime,notAfter = notBefore + 7300 天;SPKI 为 P-256;
//! - 扩展顺序 EKU(serverAuth,clientAuth) 在前、SAN(dNSName
//!   littlelaw.local) 在后,均非 critical;无 keyUsage/basicConstraints;
//! - 证书 PEM:base64 64 字符行、行间 CRLF、头尾 LF、无尾随换行;
//! - 私钥 SEC1 PEM:全 LF、标量按 32 字节定长写入;
//! - 指纹 = SHA256(cert DER) 小写 hex;SAS 见 compute_sas_pin。
//!
//! DER 手写编码保证同构;解析侧接受带/不带 NULL 的算法标识、
//! SEC1 最小编码与 PKCS#8 私钥、UTCTime/GeneralizedTime。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};
use crate::json::{self, Value};
use crate::util::{base64_decode, base64_encode, hex_encode};

pub const CERT_DAYS: i64 = 7300;
const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

// ---------------------------------------------------------------- DER 写

fn der_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let first = bytes.iter().position(|&b| b != 0).unwrap();
        let n = bytes.len() - first;
        out.push(0x80 | n as u8);
        out.extend_from_slice(&bytes[first..]);
    }
}

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 4);
    out.push(tag);
    der_len(&mut out, content.len());
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut content = Vec::new();
    for p in parts {
        content.extend_from_slice(p);
    }
    tlv(0x30, &content)
}

/// INTEGER:非负大端最小编码,最高位为 1 时补 0x00 符号字节。
fn der_integer_be(bytes: &[u8]) -> Vec<u8> {
    let mut start = 0;
    while start + 1 < bytes.len() && bytes[start] == 0 {
        start += 1;
    }
    let mag = &bytes[start..];
    let mut content = Vec::with_capacity(mag.len() + 1);
    if mag.first().map(|b| b & 0x80 != 0).unwrap_or(false) {
        content.push(0);
    }
    content.extend_from_slice(mag);
    tlv(0x02, &content)
}

fn der_oid(content: &[u8]) -> Vec<u8> {
    tlv(0x06, content)
}

/// ecdsa-with-SHA256 AlgorithmIdentifier,带 NULL 参数(basic_utils 形态)。
fn alg_id_ecdsa_sha256() -> Vec<u8> {
    seq(&[der_oid(OID_ECDSA_SHA256), tlv(0x05, &[])])
}

fn rdn(oid_last: u8, value: &str) -> Vec<u8> {
    // SET { SEQUENCE { OID 2.5.4.x, PrintableString } }
    let atv = seq(&[
        der_oid(&[0x55, 0x04, oid_last]),
        tlv(0x13, value.as_bytes()),
    ]);
    tlv(0x31, &atv)
}

fn distinguished_name(device_id: &str) -> Vec<u8> {
    seq(&[
        rdn(0x03, device_id),          // CN
        rdn(0x0a, "LittleLaw"),        // O
        rdn(0x0b, "LittleLaw Device"), // OU
    ])
}

/// unix 秒 → (年,月,日,时,分,秒) UTC(Howard Hinnant civil 算法)。
fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (
        year,
        m,
        d,
        (tod / 3600) as u32,
        ((tod % 3600) / 60) as u32,
        (tod % 60) as u32,
    )
}

fn der_time(unix_secs: i64) -> Vec<u8> {
    let (y, mo, d, h, mi, s) = civil_from_unix(unix_secs);
    if (1950..=2049).contains(&y) {
        // UTCTime YYMMDDHHMMSSZ(basic_utils 形态,金标冻结)。
        let text = format!("{:02}{:02}{:02}{:02}{:02}{:02}Z", y % 100, mo, d, h, mi, s);
        tlv(0x17, text.as_bytes())
    } else {
        // 2049 年后 UTCTime 两位年份回绕成非法有效期(Dart 现版的已知
        // 上限);Rust 侧改用 GeneralizedTime 保证书可用,解析侧两者皆收。
        let text = format!("{:04}{:02}{:02}{:02}{:02}{:02}Z", y, mo, d, h, mi, s);
        tlv(0x18, text.as_bytes())
    }
}

/// 构建自签证书 DER。给定标量/deviceId/serial/notBefore 时完全确定:
/// 签名 ECDSA-P256(SHA-256,RFC6979,无 low-S 规范化),与 Dart
/// pointycastle 同口径,金标证书应逐字节复现。
pub fn build_cert_der(
    priv_scalar: &[u8; 32],
    device_id: &str,
    serial: u64,
    not_before_unix: i64,
) -> Result<Vec<u8>> {
    let pub65 = llcrypto::p256_public_from_scalar(priv_scalar).ok_or(Error::Key)?;
    let name = distinguished_name(device_id);
    let spki = seq(&[
        seq(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_PRIME256V1)]),
        tlv(0x03, &[&[0u8][..], &pub65[..]].concat()),
    ]);
    // 扩展:EKU 在前、SAN 在后,非 critical(无 BOOLEAN 字段)。
    let eku = seq(&[
        der_oid(&[0x55, 0x1d, 0x25]),
        tlv(
            0x04,
            &seq(&[
                der_oid(&[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01]), // serverAuth
                der_oid(&[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02]), // clientAuth
            ]),
        ),
    ]);
    let san = seq(&[
        der_oid(&[0x55, 0x1d, 0x11]),
        tlv(0x04, &seq(&[tlv(0x82, b"littlelaw.local")])),
    ]);
    let extensions = tlv(0xa3, &seq(&[eku, san]));
    let tbs = seq(&[
        tlv(0xa0, &der_integer_be(&[2])), // version v3
        der_integer_be(&serial.to_be_bytes()),
        alg_id_ecdsa_sha256(),
        name.clone(), // issuer
        seq(&[
            der_time(not_before_unix),
            der_time(not_before_unix + CERT_DAYS * 86400),
        ]),
        name, // subject
        spki,
        extensions,
    ]);
    let sig = llcrypto::p256_sign(priv_scalar, &tbs).map_err(|_| Error::Key)?;
    let sig_der = seq(&[der_integer_be(&sig[..32]), der_integer_be(&sig[32..])]);
    Ok(seq(&[
        tbs,
        alg_id_ecdsa_sha256(),
        tlv(0x03, &[&[0u8][..], &sig_der[..]].concat()),
    ]))
}

// ---------------------------------------------------------------- PEM

fn pem_encode(label: &str, der: &[u8], crlf_lines: bool) -> String {
    let b64 = base64_encode(der);
    let mut lines = Vec::new();
    let mut i = 0;
    while i < b64.len() {
        let end = (i + 64).min(b64.len());
        lines.push(&b64[i..end]);
        i = end;
    }
    if lines.is_empty() {
        lines.push("");
    }
    let joiner = if crlf_lines { "\r\n" } else { "\n" };
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----",
        lines.join(joiner)
    )
}

/// 证书 PEM:base64 行间 CRLF、头尾 LF、无尾随换行(basic_utils 形态)。
pub fn cert_pem_encode(cert_der: &[u8]) -> String {
    pem_encode("CERTIFICATE", cert_der, true)
}

/// 私钥 SEC1 PEM:全 LF、无尾随换行。
pub fn key_pem_encode(priv_scalar: &[u8; 32]) -> Result<String> {
    Ok(pem_encode(
        "EC PRIVATE KEY",
        &sec1_der_encode(priv_scalar)?,
        false,
    ))
}

/// 剥 PEM 头尾与空白后 base64 解码(与 Dart derOfCertPem 同口径的超集)。
pub fn pem_decode(pem: &str) -> Result<Vec<u8>> {
    let mut body = String::new();
    for line in pem.lines() {
        let line = line.trim();
        if line.starts_with("-----") || line.is_empty() {
            continue;
        }
        body.push_str(line);
    }
    if body.is_empty() {
        return Err(Error::Format("empty PEM body"));
    }
    base64_decode(&body)
}

pub fn der_of_cert_pem(pem: &str) -> Result<Vec<u8>> {
    pem_decode(pem)
}

// ---------------------------------------------------------------- SEC1/PKCS8

/// SEC1 ECPrivateKey DER:SEQ{1, OCTET(32 字节定长标量),
/// [0] prime256v1 OID, [1] BIT STRING 公钥点}。
pub fn sec1_der_encode(priv_scalar: &[u8; 32]) -> Result<Vec<u8>> {
    let pub65 = llcrypto::p256_public_from_scalar(priv_scalar).ok_or(Error::Key)?;
    Ok(seq(&[
        der_integer_be(&[1]),
        tlv(0x04, priv_scalar),
        tlv(0xa0, &der_oid(OID_PRIME256V1)),
        tlv(0xa1, &tlv(0x03, &[&[0u8][..], &pub65[..]].concat())),
    ]))
}

/// 部分旧版 Rust 身份文件省去了前导零。仅在交给 rustls 时将显式
/// prime256v1 的 OCTET STRING 补到 32 字节，保留曲线、公钥和原文件。
pub(crate) fn sec1_for_tls(der: Vec<u8>) -> Result<Vec<u8>> {
    let root = Der::parse_full(&der)?;
    if root.tag != 0x30 {
        return Err(Error::Format("SEC1 key is not a SEQUENCE"));
    }
    let parts = root.children()?;
    if parts.len() < 3
        || parts[1].tag != 0x04
        || !(1..32).contains(&parts[1].content.len())
        || parts[2].tag != 0xa0
        || parts[2].content != der_oid(OID_PRIME256V1)
    {
        return Ok(der);
    }
    let scalar = parts[1].content;
    let mut padded = [0; 32];
    padded[32 - scalar.len()..].copy_from_slice(scalar);
    let mut content = parts[0].full.to_vec();
    content.extend(tlv(0x04, &padded));
    for part in &parts[2..] {
        content.extend_from_slice(part.full);
    }
    Ok(tlv(0x30, &content))
}

/// 解析私钥 PEM(SEC1 或 PKCS#8)→ 标量 32B。
pub fn key_pem_parse(pem: &str) -> Result<[u8; 32]> {
    key_der_parse(&pem_decode(pem)?)
}

/// 解析私钥 DER:SEC1 直解;PKCS#8(版本 0 + 算法标识 + OCTET 包 SEC1)
/// 亦接受。标量可为最小编码或定长 32B,左补零还原。
pub fn key_der_parse(der: &[u8]) -> Result<[u8; 32]> {
    let top = Der::parse_full(der)?;
    if top.tag != 0x30 {
        return Err(Error::Format("private key is not a SEQUENCE"));
    }
    let children = top.children()?;
    if children.len() < 2 {
        return Err(Error::Format("private key too short"));
    }
    // PKCS#8 第二字段是 AlgorithmIdentifier SEQUENCE;SEC1 是 OCTET STRING。
    if children[1].tag == 0x30 {
        let alg = children[1].children()?;
        if alg.is_empty() || alg[0].content != OID_EC_PUBLIC_KEY {
            return Err(Error::Format("PKCS8 algorithm is not EC"));
        }
        if alg.len() > 1 && alg[1].tag == 0x06 && alg[1].content != OID_PRIME256V1 {
            return Err(Error::Format("PKCS8 curve is not P-256"));
        }
        let inner = children
            .get(2)
            .filter(|c| c.tag == 0x04)
            .ok_or(Error::Format("PKCS8 missing privateKey octet"))?;
        return key_der_parse(inner.content);
    }
    if children[1].tag != 0x04 {
        return Err(Error::Format("SEC1 missing privateKey octet"));
    }
    let scalar = children[1].content;
    if scalar.is_empty() || scalar.len() > 32 {
        return Err(Error::Format("SEC1 scalar length invalid"));
    }
    // [0] 参数若存在须为 prime256v1。
    for extra in &children[2..] {
        if extra.tag == 0xa0 {
            let inner = extra.children()?;
            if inner.len() != 1 || inner[0].content != OID_PRIME256V1 {
                return Err(Error::Format("SEC1 curve is not P-256"));
            }
        }
    }
    let mut out = [0u8; 32];
    out[32 - scalar.len()..].copy_from_slice(scalar);
    if llcrypto::p256_public_from_scalar(&out).is_none() {
        return Err(Error::Key);
    }
    Ok(out)
}

// ---------------------------------------------------------------- DER 读

/// 单个 DER TLV 视图(content 为值字节,full 为含头完整编码)。
#[derive(Debug, Clone, Copy)]
pub struct Der<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub full: &'a [u8],
}

impl<'a> Der<'a> {
    pub fn parse(input: &'a [u8]) -> Result<(Der<'a>, &'a [u8])> {
        if input.len() < 2 {
            return Err(Error::Format("DER truncated"));
        }
        let tag = input[0];
        if tag & 0x1f == 0x1f {
            return Err(Error::Format("DER multi-byte tag unsupported"));
        }
        let first_len = input[1];
        let (len, header) = if first_len & 0x80 == 0 {
            (first_len as usize, 2)
        } else {
            let n = (first_len & 0x7f) as usize;
            if n == 0 || n > 4 || input.len() < 2 + n {
                return Err(Error::Format("DER bad length"));
            }
            let mut len = 0usize;
            for &b in &input[2..2 + n] {
                len = (len << 8) | b as usize;
            }
            (len, 2 + n)
        };
        if input.len() < header + len {
            return Err(Error::Format("DER truncated value"));
        }
        Ok((
            Der {
                tag,
                content: &input[header..header + len],
                full: &input[..header + len],
            },
            &input[header + len..],
        ))
    }

    pub fn parse_full(input: &'a [u8]) -> Result<Der<'a>> {
        let (der, rest) = Der::parse(input)?;
        if !rest.is_empty() {
            return Err(Error::Format("DER trailing bytes"));
        }
        Ok(der)
    }

    pub fn children(&self) -> Result<Vec<Der<'a>>> {
        let mut out = Vec::new();
        let mut rest = self.content;
        while !rest.is_empty() {
            let (child, next) = Der::parse(rest)?;
            out.push(child);
            rest = next;
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------- 证书解析

#[derive(Debug, Clone)]
pub struct CertInfo {
    pub serial: Vec<u8>,
    pub subject_cn: Option<String>,
    pub issuer_cn: Option<String>,
    pub not_before_unix: i64,
    pub not_after_unix: i64,
    pub public_point65: [u8; 65],
    /// TBS 完整编码(验签用)。
    pub tbs_der: Vec<u8>,
    /// 签名 r||s 64B。
    pub signature_r_s: [u8; 64],
}

fn parse_name_cn(name: &Der) -> Option<String> {
    for rdn in name.children().ok()? {
        for atv in rdn.children().ok()? {
            let parts = atv.children().ok()?;
            if parts.len() == 2 && parts[0].content == [0x55, 0x04, 0x03] {
                return String::from_utf8(parts[1].content.to_vec()).ok();
            }
        }
    }
    None
}

fn unix_from_civil(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    // civil → days(Hinnant),与 civil_from_unix 互逆。
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy.rem_euclid(400);
    let mp = if mo > 2 { mo - 3 } else { mo + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    days * 86400 + h as i64 * 3600 + mi as i64 * 60 + s as i64
}

fn parse_der_time(der: &Der) -> Result<i64> {
    let text = std::str::from_utf8(der.content).map_err(|_| Error::Format("bad time"))?;
    let digits = |s: &str| {
        s.parse::<i64>()
            .map_err(|_| Error::Format("bad time digits"))
    };
    match der.tag {
        0x17 if text.len() == 13 && text.ends_with('Z') => {
            let yy = digits(&text[0..2])?;
            let year = if yy < 50 { 2000 + yy } else { 1900 + yy };
            Ok(unix_from_civil(
                year,
                digits(&text[2..4])? as u32,
                digits(&text[4..6])? as u32,
                digits(&text[6..8])? as u32,
                digits(&text[8..10])? as u32,
                digits(&text[10..12])? as u32,
            ))
        }
        0x18 if text.len() == 15 && text.ends_with('Z') => Ok(unix_from_civil(
            digits(&text[0..4])?,
            digits(&text[4..6])? as u32,
            digits(&text[6..8])? as u32,
            digits(&text[8..10])? as u32,
            digits(&text[10..12])? as u32,
            digits(&text[12..14])? as u32,
        )),
        _ => Err(Error::Format("unsupported time format")),
    }
}

fn check_alg_id(der: &Der) -> Result<()> {
    // 接受带 NULL 参数(basic_utils)与无参数(标准)两种形态。
    let parts = der.children()?;
    if parts.is_empty() || parts[0].tag != 0x06 || parts[0].content != OID_ECDSA_SHA256 {
        return Err(Error::Format(
            "signature algorithm is not ecdsa-with-SHA256",
        ));
    }
    if parts.len() > 2 || (parts.len() == 2 && parts[1].tag != 0x05) {
        return Err(Error::Format("bad AlgorithmIdentifier parameters"));
    }
    Ok(())
}

/// 解析证书 DER,提取身份通路所需字段。结构校验与 Dart 侧等价:
/// 算法须 ecdsa-with-SHA256、SPKI 须 P-256 未压缩点。
pub fn parse_cert_der(cert_der: &[u8]) -> Result<CertInfo> {
    let top = Der::parse_full(cert_der)?;
    if top.tag != 0x30 {
        return Err(Error::Format("certificate is not a SEQUENCE"));
    }
    let parts = top.children()?;
    if parts.len() != 3 {
        return Err(Error::Format("certificate must have 3 parts"));
    }
    check_alg_id(&parts[1])?;
    let tbs = &parts[0];
    let fields = tbs.children()?;
    // [0] version 可选;其后 serial/alg/issuer/validity/subject/spki。
    let base = if !fields.is_empty() && fields[0].tag == 0xa0 {
        1
    } else {
        0
    };
    if fields.len() < base + 6 {
        return Err(Error::Format("TBSCertificate too short"));
    }
    check_alg_id(&fields[base + 1])?;
    let validity = fields[base + 3].children()?;
    if validity.len() != 2 {
        return Err(Error::Format("bad validity"));
    }
    let spki = fields[base + 5].children()?;
    if spki.len() != 2 {
        return Err(Error::Format("bad SPKI"));
    }
    let spki_alg = spki[0].children()?;
    if spki_alg.len() != 2
        || spki_alg[0].content != OID_EC_PUBLIC_KEY
        || spki_alg[1].content != OID_PRIME256V1
    {
        return Err(Error::Format("SPKI is not P-256"));
    }
    let bit_string = spki[1].content;
    if bit_string.len() != 66 || bit_string[0] != 0 || bit_string[1] != 0x04 {
        return Err(Error::Format("SPKI point is not uncompressed 65B"));
    }
    let mut public_point65 = [0u8; 65];
    public_point65.copy_from_slice(&bit_string[1..]);
    if !llcrypto::p256_is_valid_public(&public_point65) {
        return Err(Error::Key);
    }
    // 签名 BIT STRING 内是 SEQUENCE { INTEGER r, INTEGER s }。
    let sig_bits = parts[2].content;
    if sig_bits.is_empty() || sig_bits[0] != 0 {
        return Err(Error::Format("bad signature BIT STRING"));
    }
    let sig_seq = Der::parse_full(&sig_bits[1..])?;
    let rs = sig_seq.children()?;
    if rs.len() != 2 {
        return Err(Error::Format("bad ECDSA signature"));
    }
    let mut signature_r_s = [0u8; 64];
    for (i, int) in rs.iter().enumerate() {
        let mag: &[u8] = if int.content.len() > 1 && int.content[0] == 0 {
            &int.content[1..]
        } else {
            int.content
        };
        if mag.is_empty() || mag.len() > 32 {
            return Err(Error::Format("ECDSA r/s length invalid"));
        }
        signature_r_s[i * 32 + 32 - mag.len()..(i + 1) * 32].copy_from_slice(mag);
    }
    Ok(CertInfo {
        serial: fields[base].content.to_vec(),
        subject_cn: parse_name_cn(&fields[base + 4]),
        issuer_cn: parse_name_cn(&fields[base + 2]),
        not_before_unix: parse_der_time(&validity[0])?,
        not_after_unix: parse_der_time(&validity[1])?,
        public_point65,
        tbs_der: tbs.full.to_vec(),
        signature_r_s,
    })
}

/// 证书公钥点 65B(ECDH/验签入口)。
pub fn public_point65_of_cert_der(cert_der: &[u8]) -> Result<[u8; 65]> {
    Ok(parse_cert_der(cert_der)?.public_point65)
}

/// 指纹 = SHA256(cert DER) 小写 hex(全网信任锚)。
pub fn fingerprint_of_cert_der(cert_der: &[u8]) -> String {
    hex_encode(&llcrypto::sha256(cert_der))
}

pub fn fingerprint_of_cert_pem(pem: &str) -> Result<String> {
    Ok(fingerprint_of_cert_der(&der_of_cert_pem(pem)?))
}

/// SAS 短认证串:两指纹排序后 SHA256("littlelaw-sas-v1:a:b"),
/// 取大端 u32 & 0x7fffffff % 1000000,补零 6 位。
pub fn compute_sas_pin(fingerprint_a: &str, fingerprint_b: &str) -> String {
    let (lo, hi) = if fingerprint_a <= fingerprint_b {
        (fingerprint_a, fingerprint_b)
    } else {
        (fingerprint_b, fingerprint_a)
    };
    let digest = llcrypto::sha256(format!("littlelaw-sas-v1:{lo}:{hi}").as_bytes());
    let n = (u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) & 0x7fff_ffff)
        % 1_000_000;
    format!("{n:06}")
}

// ---------------------------------------------------------------- 身份文件

#[derive(Debug, Clone)]
pub struct Identity {
    pub device_id: String,
    pub device_name: String,
    pub device_model: String,
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: String,
}

const CERT_FILE: &str = "identity.crt";
const KEY_FILE: &str = "identity.key";
const META_FILE: &str = "identity.json";

/// 清掉只读属性(Windows 上只读文件既不能 truncate 也不能被
/// rename 覆盖,均报 ERROR_ACCESS_DENIED;身份文件被同步盘/杀软
/// 标只读或旧版残留 .tmp 只读时,先清属性再重试一次)。
/// 非只读或清不掉返回 false,调用方保留原始错误上报。
fn clear_readonly(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let mut perms = meta.permissions();
    if !perms.readonly() {
        return false;
    }
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(path, perms).is_ok()
}

pub(crate) fn atomic_write(path: &Path, content: &[u8]) -> Result<()> {
    let tmp = path.with_extension(match path.extension() {
        Some(ext) => format!("{}.tmp", ext.to_string_lossy()),
        None => "tmp".to_string(),
    });
    // 必须在写句柄上 sync_all:Windows 的 FlushFileBuffers 要求
    // GENERIC_WRITE,只读句柄(File::open)sync 必报
    // ERROR_ACCESS_DENIED(os error 5)——旧实现先 fs::write 再
    // File::open(&tmp).sync_all(),Unix 上 fsync 只读 fd 合法故
    // 一直正常,Windows 首启建身份三文件第一步即 -3 失败。
    let write_tmp = |tmp: &Path| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(tmp)?;
        file.write_all(content)?;
        // Dart 侧 flush:true 后 rename;断电级持久化需 sync_all,
        // 在写句柄上做以对齐"原子写"承诺(见上 Windows 说明)。
        file.sync_all()
    };
    if let Err(e) = write_tmp(&tmp) {
        // 残留 .tmp 被标只读时清属性重试一次,其余如实上报。
        if !(clear_readonly(&tmp) && write_tmp(&tmp).is_ok()) {
            return Err(Error::io_ctx(
                format!("write identity temp file {}", tmp.display()),
                e,
            ));
        }
    }
    if let Err(e) = fs::rename(&tmp, path) {
        // Windows rename 覆盖只读目标同样 ACCESS_DENIED。
        if clear_readonly(path) {
            fs::rename(&tmp, path).map_err(|e| {
                Error::io_ctx(
                    format!("rename {} -> {}", tmp.display(), path.display()),
                    e,
                )
            })?;
        } else {
            return Err(Error::io_ctx(
                format!("rename {} -> {}", tmp.display(), path.display()),
                e,
            ));
        }
    }
    Ok(())
}

fn meta_json(device_id: &str, device_name: &str, device_model: &str) -> String {
    Value::Object(vec![
        ("deviceId".into(), Value::str(device_id)),
        ("deviceName".into(), Value::str(device_name)),
        ("deviceModel".into(), Value::str(device_model)),
    ])
    .to_json()
}

fn recover_meta_from_cert(cert_pem: &str) -> Result<(String, String, String)> {
    let der = der_of_cert_pem(cert_pem)?;
    let cn = parse_cert_der(&der)?.subject_cn.unwrap_or_default();
    // 与 Dart 正则 CN=([0-9a-fA-F-]{36}) 等价:36 字符 hex/连字符。
    let valid = cn.len() == 36 && cn.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if !valid {
        return Err(Error::Io(
            "identity meta lost and cert CN unreadable; explicit recovery required".into(),
        ));
    }
    Ok((cn, "已恢复设备".to_string(), String::new()))
}

fn fallback_model() -> String {
    if let Ok(host) = std::env::var("HOSTNAME") {
        if !host.is_empty() {
            return host;
        }
    }
    fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown".to_string())
}

fn default_name(model: &str) -> String {
    let label = if cfg!(target_os = "android") {
        "安卓"
    } else if cfg!(target_os = "ios") {
        "苹果"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "LittleLaw"
    };
    format!("{label}-{model}")
}

fn uuid_v4() -> Result<String> {
    let mut b = [0u8; 16];
    llcrypto::random_bytes_result(&mut b).map_err(Error::Io)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex_encode(&b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

fn now_unix() -> (i64, u64) {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (dur.as_secs() as i64, dur.as_millis() as u64)
}

impl Identity {
    /// 加载已有身份,不存在则生成(与 Dart Identity.loadOrCreate 同语义):
    /// cert+key 存在即加载,meta 缺失/损坏从证书 CN 恢复并回写;
    /// 生成时三文件 temp+rename 原子写,顺序 证书→私钥→meta。
    pub fn load_or_create(
        data_dir: &Path,
        device_name: Option<&str>,
        device_model: Option<&str>,
    ) -> Result<Identity> {
        fs::create_dir_all(data_dir).map_err(|e| {
            Error::io_ctx(format!("create data dir {}", data_dir.display()), e)
        })?;
        let cert_file = data_dir.join(CERT_FILE);
        let key_file = data_dir.join(KEY_FILE);
        let meta_file = data_dir.join(META_FILE);

        if cert_file.exists() && key_file.exists() {
            let cert_pem = fs::read_to_string(&cert_file).map_err(|e| {
                Error::io_ctx(format!("read identity cert {}", cert_file.display()), e)
            })?;
            let key_pem = fs::read_to_string(&key_file).map_err(|e| {
                Error::io_ctx(format!("read identity key {}", key_file.display()), e)
            })?;
            let (mut device_id, mut name, mut model) = match fs::read_to_string(&meta_file)
                .ok()
                .and_then(|text| json::parse(&text).ok())
                .and_then(|v| {
                    let id = v.get("deviceId")?.as_str()?.to_string();
                    if id.is_empty() {
                        return None;
                    }
                    Some((
                        id,
                        v.get("deviceName")
                            .and_then(|x| x.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        v.get("deviceModel")
                            .and_then(|x| x.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    ))
                }) {
                Some(meta) => meta,
                None => {
                    let meta = recover_meta_from_cert(&cert_pem)?;
                    atomic_write(&meta_file, meta_json(&meta.0, &meta.1, &meta.2).as_bytes())?;
                    meta
                }
            };
            // 型号为空或自动生成的 "Unknown"(壳没传型号时
            // fallback_model 在 iOS 上取不到 HOSTNAME 的产物)
            // 时,壳后来传的真型号要能补上并落盘;真型号不覆盖。
            if model.is_empty() || model == "Unknown" {
                if let Some(m) = device_model.filter(|m| !m.is_empty()) {
                    model = m.to_string();
                    atomic_write(&meta_file, meta_json(&device_id, &name, &model).as_bytes())?;
                }
            }
            // 名称同理:已有身份的名称是自动生成的
            // (空 / "<平台>-Unknown" / default_name(model),
            // 如真机「苹果-Unknown」)时,壳传的真设备名
            // (UIDevice/Host 名)补上并落盘,否则壳修好传名
            // 后老安装永远顶着 Unknown。用户改过的真名
            // 不在此列,绝不覆盖。
            let name_is_auto =
                name.is_empty() || name.ends_with("-Unknown") || name == default_name(&model);
            if name_is_auto {
                if let Some(n) = device_name.filter(|n| !n.is_empty() && *n != name) {
                    name = n.to_string();
                    atomic_write(&meta_file, meta_json(&device_id, &name, &model).as_bytes())?;
                }
            }
            let _ = &mut device_id;
            return Ok(Identity {
                fingerprint: fingerprint_of_cert_pem(&cert_pem)?,
                device_id,
                device_name: name,
                device_model: model,
                cert_pem,
                key_pem,
            });
        }

        let device_id = uuid_v4()?;
        let model = device_model
            .filter(|m| !m.is_empty())
            .map(|m| m.to_string())
            .unwrap_or_else(fallback_model);
        let name = device_name
            .filter(|n| !n.is_empty())
            .map(|n| n.to_string())
            .unwrap_or_else(|| default_name(&model));
        let (priv_scalar, _pub65) =
            llcrypto::p256_generate_keypair_result().map_err(Error::Io)?;
        let (now_secs, now_millis) = now_unix();
        let cert_der = build_cert_der(&priv_scalar, &device_id, now_millis, now_secs)?;
        let cert_pem = cert_pem_encode(&cert_der);
        let key_pem = key_pem_encode(&priv_scalar)?;
        atomic_write(&cert_file, cert_pem.as_bytes())?;
        atomic_write(&key_file, key_pem.as_bytes())?;
        atomic_write(&meta_file, meta_json(&device_id, &name, &model).as_bytes())?;
        Ok(Identity {
            fingerprint: fingerprint_of_cert_der(&cert_der),
            device_id,
            device_name: name,
            device_model: model,
            cert_pem,
            key_pem,
        })
    }

    /// 持久化改名(只覆盖名称,型号不变)。
    pub fn rename(&mut self, data_dir: &Path, new_name: &str) -> Result<()> {
        self.device_name = new_name.to_string();
        atomic_write(
            &data_dir.join(META_FILE),
            meta_json(&self.device_id, new_name, &self.device_model).as_bytes(),
        )
    }

    pub fn cert_der(&self) -> Result<Vec<u8>> {
        der_of_cert_pem(&self.cert_pem)
    }

    pub fn private_scalar(&self) -> Result<[u8; 32]> {
        key_pem_parse(&self.key_pem)
    }

    /// 身份签名 r||s 64B(ECDSA-P256/SHA-256/RFC6979)。
    pub fn sign_message(&self, message: &[u8]) -> Result<[u8; 64]> {
        llcrypto::p256_sign(&self.private_scalar()?, message).map_err(|_| Error::Key)
    }

    /// 用证书公钥验签;证书/签名格式无效返回 false(与 Dart 同口径)。
    pub fn verify_with_cert_der(cert_der: &[u8], message: &[u8], sig64: &[u8]) -> bool {
        if sig64.len() != 64 || cert_der.is_empty() {
            return false;
        }
        let Ok(pub65) = public_point65_of_cert_der(cert_der) else {
            return false;
        };
        let sig: [u8; 64] = sig64.try_into().unwrap();
        matches!(llcrypto::p256_verify(&pub65, message, &sig), Ok(true))
    }
}

/// 仅改 meta 里的设备名(FFI 用:不加载整身份)。
pub fn rename_in_dir(data_dir: &Path, new_name: &str) -> Result<()> {
    let meta_file: PathBuf = data_dir.join(META_FILE);
    let text = fs::read_to_string(&meta_file).map_err(|e| {
        Error::io_ctx(format!("read identity meta {}", meta_file.display()), e)
    })?;
    let v = json::parse(&text)?;
    let device_id = v
        .get("deviceId")
        .and_then(|x| x.as_str())
        .ok_or(Error::Format("identity meta missing deviceId"))?;
    let model = v
        .get("deviceModel")
        .and_then(|x| x.as_str())
        .unwrap_or_default();
    atomic_write(&meta_file, meta_json(device_id, new_name, model).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip() {
        for secs in [0, 1735689600, 2365987200, -1, 4102444800] {
            let (y, mo, d, h, mi, s) = civil_from_unix(secs);
            assert_eq!(unix_from_civil(y, mo, d, h, mi, s), secs);
        }
        assert_eq!(civil_from_unix(1735689600), (2025, 1, 1, 0, 0, 0));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "llcore-identity-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn set_readonly(path: &Path, readonly: bool) {
        let mut perms = fs::metadata(path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(readonly);
        fs::set_permissions(path, perms).unwrap();
    }

    /// Windows 首启回归:atomic_write 须在写句柄上 sync_all
    /// (只读句柄 FlushFileBuffers 必 ACCESS_DENIED),且只读的
    /// 目标文件/残留 .tmp 不得让覆盖写失败。Unix 上只读文件
    /// rename 本就可覆盖,这里主要锁行为不回退;真 Windows
    /// 语义靠写句柄 sync 的实现本身。
    #[test]
    fn atomic_write_overwrites_readonly_dest_and_tmp() {
        let dir = temp_dir("atomic");
        let path = dir.join("identity.json");
        atomic_write(&path, b"v1").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"v1");

        set_readonly(&path, true);
        atomic_write(&path, b"v2").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"v2");

        // 残留只读 .tmp(上次失败/同步盘标记)同样要能覆盖。
        let tmp = dir.join("identity.json.tmp");
        fs::write(&tmp, b"stale").unwrap();
        set_readonly(&tmp, true);
        atomic_write(&path, b"v3").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"v3");
        assert!(!tmp.exists(), "tmp should be renamed away");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_or_create_nested_dir_then_reload_same_identity() {
        // 模拟 Windows AppData 深层路径首启:目录不存在须逐级建,
        // 三文件落盘后重载同一 deviceId(不重新生成)。
        let base = temp_dir("nested");
        let dir = base.join("AppData").join("Roaming").join("LittleLaw");
        let first = Identity::load_or_create(&dir, Some("这台电脑"), Some("Windows 11"))
            .expect("first create in nested dir");
        for name in [CERT_FILE, KEY_FILE, META_FILE] {
            assert!(dir.join(name).exists(), "{name} should exist");
        }
        let second = Identity::load_or_create(&dir, Some("这台电脑"), Some("Windows 11"))
            .expect("reload");
        assert_eq!(first.device_id, second.device_id);
        assert_eq!(first.fingerprint, second.fingerprint);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn load_or_create_error_names_the_path() {
        // dataDir 指向已存在的文件:建目录必失败,明细须带路径,
        // 不能只剩裸 os error(壳据此定位 -3)。
        let dir = temp_dir("notdir");
        let file = dir.join("occupied");
        fs::write(&file, b"x").unwrap();
        let err = Identity::load_or_create(&file, None, None).unwrap_err();
        assert_eq!(err.code(), crate::error::LLCORE_ERR_IO);
        let text = err.to_string();
        assert!(text.contains("create data dir"), "{text}");
        assert!(text.contains("occupied"), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_pem_preserves_all_leading_zeroes() {
        let mut scalar = [0u8; 32];
        scalar[31] = 1;
        let pem = key_pem_encode(&scalar).unwrap();
        assert_eq!(key_pem_parse(&pem).unwrap(), scalar);
        let der = pem_decode(&pem).unwrap();
        let fields = Der::parse_full(&der).unwrap().children().unwrap();
        assert_eq!(fields[1].content, &scalar[..]);
        let old_der = seq(&[
            fields[0].full.to_vec(),
            tlv(0x04, &[1]),
            fields[2].full.to_vec(),
            fields[3].full.to_vec(),
        ]);
        assert_eq!(sec1_for_tls(old_der).unwrap(), der);
    }
}
