//! llcore 统一错误类型与 C ABI 错误码映射。
//!
//! 码值与 llcrypto ll_* 对齐:0 成功,1 验签不通过(仅 verify 类),
//! 负数错误:-1 参数,-2 认证失败,-3 IO/随机源,-4 密钥/点无效;
//! llcore 新增:-5 格式/解析无效,-6 输出缓冲不足(所需长度已回写),
//! -7 store 数据库错误(阶段 3)。

use std::fmt;
use std::os::raw::c_int;

pub const LLCORE_OK: c_int = 0;
pub const LLCORE_INVALID_SIGNATURE: c_int = 1;
pub const LLCORE_ERR_ARG: c_int = -1;
pub const LLCORE_ERR_AUTH: c_int = -2;
pub const LLCORE_ERR_IO: c_int = -3;
pub const LLCORE_ERR_KEY: c_int = -4;
pub const LLCORE_ERR_FORMAT: c_int = -5;
pub const LLCORE_ERR_BUFFER: c_int = -6;
pub const LLCORE_ERR_STORE: c_int = -7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 参数无效(长度/区间/空值)。
    Arg(&'static str),
    /// GCM 认证失败(篡改/口令错误/AAD 不符)。
    Auth,
    /// 文件 IO 或随机源失败。
    Io(String),
    /// 私钥标量/公钥点无效。
    Key,
    /// 字节/文本格式无效(解析失败、版本不支持、校验不符)。
    Format(&'static str),
    /// store 层数据库错误(SQLite 错误/约束/对端不存在等)。
    Store(String),
}

impl Error {
    pub fn code(&self) -> c_int {
        match self {
            Error::Arg(_) => LLCORE_ERR_ARG,
            Error::Auth => LLCORE_ERR_AUTH,
            Error::Io(_) => LLCORE_ERR_IO,
            Error::Key => LLCORE_ERR_KEY,
            Error::Format(_) => LLCORE_ERR_FORMAT,
            Error::Store(_) => LLCORE_ERR_STORE,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Arg(m) => write!(f, "invalid argument: {m}"),
            Error::Auth => write!(f, "authentication failed"),
            Error::Io(m) => write!(f, "io error: {m}"),
            Error::Key => write!(f, "invalid key"),
            Error::Format(m) => write!(f, "invalid format: {m}"),
            Error::Store(m) => write!(f, "store error: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
