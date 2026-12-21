//! 最小 JSON 值模型:解析 + 序列化,键序保持插入序。
//!
//! 序列化与 Dart jsonEncode 对齐:紧凑无空格、非 ASCII 原样 UTF-8、
//! 字符串只转义 `"` `\` 与控制字符(\b \f \n \r \t,其余 \u00XX)。
//! 数字保留原文(候选 index / ts 等整数不丢精度),as_i64 按需取值。

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    /// 数字原文(如 "1735689600000"、"0")。
    Num(String),
    Str(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    pub fn str(s: impl Into<String>) -> Value {
        Value::Str(s.into())
    }
    pub fn int(n: i64) -> Value {
        Value::Num(n.to_string())
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Num(raw) => raw.parse::<i64>().ok().or_else(|| {
                raw.parse::<f64>().ok().and_then(|f| {
                    if f.fract() == 0.0 && f.abs() < 9.3e18 {
                        Some(f as i64)
                    } else {
                        None
                    }
                })
            }),
            _ => None,
        }
    }
    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    pub fn to_json(&self) -> String {
        let mut s = String::new();
        self.write(&mut s);
        s
    }

    fn write(&self, out: &mut String) {
        match self {
            Value::Null => out.push_str("null"),
            Value::Bool(true) => out.push_str("true"),
            Value::Bool(false) => out.push_str("false"),
            Value::Num(raw) => out.push_str(raw),
            Value::Str(s) => write_json_string(s, out),
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Value::Object(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
}

/// Dart jsonEncode 字符串转义口径。
pub fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn parse(text: &str) -> Result<Value> {
    let bytes = text.as_bytes();
    let mut p = Parser { bytes, pos: 0, depth: 0 };
    p.skip_ws();
    let v = p.value()?;
    p.skip_ws();
    if p.pos != bytes.len() {
        return Err(Error::Format("trailing data after JSON"));
    }
    Ok(v)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }
    fn expect(&mut self, b: u8) -> Result<()> {
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(Error::Format("unexpected JSON byte"))
        }
    }
    fn value(&mut self) -> Result<Value> {
        self.depth += 1;
        if self.depth > 128 {
            return Err(Error::Format("JSON nesting too deep"));
        }
        let v = match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Value::Str(self.string()?)),
            Some(b't') => self.literal("true", Value::Bool(true)),
            Some(b'f') => self.literal("false", Value::Bool(false)),
            Some(b'n') => self.literal("null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(Error::Format("unexpected JSON value")),
        };
        self.depth -= 1;
        v
    }
    fn literal(&mut self, word: &str, v: Value) -> Result<Value> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(v)
        } else {
            Err(Error::Format("bad JSON literal"))
        }
    }
    fn number(&mut self) -> Result<Value> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| Error::Format("bad JSON number"))?;
        // 与 Dart 一致:非法数字形态(如 "-"、"1e")直接拒绝。
        if raw.parse::<f64>().is_err() {
            return Err(Error::Format("bad JSON number"));
        }
        Ok(Value::Num(raw.to_string()))
    }
    fn string(&mut self) -> Result<String> {
        self.expect(b'"')?;
        let mut s = String::new();
        loop {
            let b = self.peek().ok_or(Error::Format("unterminated JSON string"))?;
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(s);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek().ok_or(Error::Format("bad JSON escape"))?;
                    self.pos += 1;
                    match esc {
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        b'/' => s.push('/'),
                        b'b' => s.push('\u{08}'),
                        b'f' => s.push('\u{0c}'),
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        b'u' => {
                            let cp = self.hex4()?;
                            if (0xd800..0xdc00).contains(&cp) {
                                // 高代理:尝试配对低代理,孤代理按 U+FFFD
                                // (Dart 保留孤代理码元,Rust String 无法表示)。
                                if self.bytes[self.pos..].starts_with(b"\\u") {
                                    let save = self.pos;
                                    self.pos += 2;
                                    match self.hex4() {
                                        Ok(lo) if (0xdc00..0xe000).contains(&lo) => {
                                            let c = 0x10000
                                                + ((cp - 0xd800) << 10)
                                                + (lo - 0xdc00);
                                            s.push(char::from_u32(c).unwrap_or('\u{fffd}'));
                                        }
                                        _ => {
                                            self.pos = save;
                                            s.push('\u{fffd}');
                                        }
                                    }
                                } else {
                                    s.push('\u{fffd}');
                                }
                            } else if (0xdc00..0xe000).contains(&cp) {
                                s.push('\u{fffd}');
                            } else {
                                s.push(char::from_u32(cp).ok_or(Error::Format("bad \\u"))?);
                            }
                        }
                        _ => return Err(Error::Format("bad JSON escape")),
                    }
                }
                0x00..=0x1f => return Err(Error::Format("control char in JSON string")),
                _ => {
                    // 多字节 UTF-8:按字符推进(输入已是 &str,边界安全)。
                    let rest = std::str::from_utf8(&self.bytes[self.pos..])
                        .map_err(|_| Error::Format("bad UTF-8 in JSON"))?;
                    let c = rest.chars().next().unwrap();
                    s.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
    }
    fn hex4(&mut self) -> Result<u32> {
        if self.pos + 4 > self.bytes.len() {
            return Err(Error::Format("bad \\u escape"));
        }
        let raw = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| Error::Format("bad \\u escape"))?;
        let v = u32::from_str_radix(raw, 16).map_err(|_| Error::Format("bad \\u escape"))?;
        self.pos += 4;
        Ok(v)
    }
    fn object(&mut self) -> Result<Value> {
        self.expect(b'{')?;
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Object(pairs));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            self.skip_ws();
            let val = self.value()?;
            pairs.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Object(pairs));
                }
                _ => return Err(Error::Format("bad JSON object")),
            }
        }
    }
    fn array(&mut self) -> Result<Value> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err(Error::Format("bad JSON array")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dart_style_serialize() {
        let v = Value::Object(vec![
            ("a".into(), Value::str("金\"\\\n\u{1}")),
            ("n".into(), Value::int(1735689600000)),
            ("arr".into(), Value::Array(vec![Value::str("x"), Value::int(0)])),
        ]);
        assert_eq!(
            v.to_json(),
            "{\"a\":\"金\\\"\\\\\\n\\u0001\",\"n\":1735689600000,\"arr\":[\"x\",0]}"
        );
    }

    #[test]
    fn parse_roundtrip() {
        let text = "{\"v\":1,\"s\":\"\\u91d1\\ud83d\\ude00\",\"a\":[1,-2.5e3,true,null]}";
        let v = parse(text).unwrap();
        assert_eq!(v.get("v").unwrap().as_i64(), Some(1));
        assert_eq!(v.get("s").unwrap().as_str(), Some("金😀"));
        assert!(parse("{bad}").is_err());
        assert!(parse("[1,]").is_err());
        assert!(parse("1 2").is_err());
    }
}
