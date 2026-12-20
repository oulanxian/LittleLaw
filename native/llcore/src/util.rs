//! 小工具:hex / base64(标准与 URL 安全)手写实现,零依赖。
//! 编码与 Dart base64Encode/base64Url.encode 逐字节一致(带 '=' 填充);
//! 解码容忍缺填充与空白(超集兼容,不改变合法输入的解码结果)。

use crate::error::{Error, Result};

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let b = text.as_bytes();
    if b.len() % 2 != 0 {
        return Err(Error::Format("odd hex length"));
    }
    let val = |c: u8| -> Result<u8> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err(Error::Format("bad hex char")),
        }
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Ok(out)
}

const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64_encode_with(bytes: &[u8], alphabet: &[u8; 64]) -> String {
    let mut s = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        s.push(alphabet[(n >> 18) as usize & 63] as char);
        s.push(alphabet[(n >> 12) as usize & 63] as char);
        s.push(if chunk.len() > 1 {
            alphabet[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if chunk.len() > 2 {
            alphabet[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

pub fn base64_encode(bytes: &[u8]) -> String {
    b64_encode_with(bytes, B64_STD)
}

pub fn base64url_encode(bytes: &[u8]) -> String {
    b64_encode_with(bytes, B64_URL)
}

/// 解码 base64/base64url(字母表自动兼容 '+'/'/' 与 '-'/'_'),
/// 容忍缺 '=' 填充与空白字符;长度 %4==1 或非法字符报错。
pub fn base64_decode(text: &str) -> Result<Vec<u8>> {
    let mut vals: Vec<u8> = Vec::with_capacity(text.len());
    for &c in text.as_bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return Err(Error::Format("bad base64 char")),
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        return Err(Error::Format("bad base64 length"));
    }
    let mut out = Vec::with_capacity(vals.len() / 4 * 3 + 3);
    for chunk in vals.chunks(4) {
        let mut n: u32 = 0;
        for i in 0..4 {
            n = (n << 6) | (*chunk.get(i).unwrap_or(&0) as u32);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_roundtrip_and_padding() {
        for (raw, std, url) in [
            (&b""[..], "", ""),
            (&b"f"[..], "Zg==", "Zg=="),
            (&b"fo"[..], "Zm8=", "Zm8="),
            (&b"foo"[..], "Zm9v", "Zm9v"),
            (&[0xfb, 0xff, 0xfe][..], "+//+", "-__-"),
        ] {
            assert_eq!(base64_encode(raw), std);
            assert_eq!(base64url_encode(raw), url);
            assert_eq!(base64_decode(std).unwrap(), raw);
            assert_eq!(base64_decode(url.trim_end_matches('=')).unwrap(), raw);
        }
        assert!(base64_decode("Z").is_err());
        assert!(base64_decode("Zm9!").is_err());
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(hex_encode(&[0, 0xab, 0xff]), "00abff");
        assert_eq!(hex_decode("00ABff").unwrap(), vec![0, 0xab, 0xff]);
        assert!(hex_decode("abc").is_err());
    }
}
