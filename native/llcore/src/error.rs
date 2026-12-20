//! llcore 统一错误类型与 C ABI 错误码映射。
//!
//! 码值与 llcrypto ll_* 对齐:0 成功,1 验签不通过(仅 verify 类),
//! 负数错误:-1 参数,-2 认证失败,-3 IO/随机源,-4 密钥/点无效;
//! llcore 新增:-5 格式/解析无效,-6 输出缓冲不足(所需长度已回写),
//! -7 store 数据库错误(阶段 3)。
//!
//! 错误码只是粗分类:-3 同时覆盖建目录/读写身份文件/随机源/绑端口,
//! 壳只看码无法定位(Windows 首启 -3 曾无从下手)。故 FFI 入口失败时
//! 把完整明细(含操作、路径与 OS 错误号)写入线程本地 last-error,
//! 壳经 [`llcore_last_error_message`] 取回展示;成功时清空。

use std::cell::RefCell;
use std::fmt;
use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};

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
    /// 带操作上下文的 IO 错误:`{context}: {os error}`。裸
    /// `From<io::Error>` 只剩 "Access is denied. (os error 5)",
    /// 看不出是建目录、写身份还是 rename 失败;凡路径相关 IO
    /// 都应经此构造,把操作与路径带进明细。
    pub fn io_ctx(context: impl fmt::Display, e: std::io::Error) -> Error {
        Error::Io(format!("{context}: {e}"))
    }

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

// ---------------------------------------------------------- last-error 明细

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

/// FFI 入口失败时记录明细(同线程取回);成功路径调 [`clear_last_error`]。
pub fn set_last_error(message: impl Into<String>) {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = message.into());
}

pub fn clear_last_error() {
    LAST_ERROR.with(|slot| slot.borrow_mut().clear());
}

pub fn last_error_message() -> String {
    LAST_ERROR.with(|slot| slot.borrow().clone())
}

/// 取本线程最近一次 llcore FFI 失败的明细文本(UTF-8,无 NUL)。
/// 变长输出三元组:缓冲不足返回 LLCORE_ERR_BUFFER 并回写所需长度,
/// 可先 out=NULL/out_cap=0 探长;无失败记录时长度为 0、返回 OK。
/// 明细只保证与同线程紧邻的上一次失败对应,壳须在失败后立即取。
///
/// # Safety
/// out 可写 out_cap 字节(out_cap=0 时可为 NULL),out_len 可写。
#[no_mangle]
pub unsafe extern "C" fn llcore_last_error_message(
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    match catch_unwind(AssertUnwindSafe(|| {
        if out_len.is_null() {
            return LLCORE_ERR_ARG;
        }
        let message = last_error_message();
        *out_len = message.len();
        if out_cap < message.len() {
            return LLCORE_ERR_BUFFER;
        }
        if !message.is_empty() {
            if out.is_null() {
                return LLCORE_ERR_ARG;
            }
            std::ptr::copy_nonoverlapping(message.as_ptr(), out, message.len());
        }
        LLCORE_OK
    })) {
        Ok(code) => code,
        Err(_) => LLCORE_ERR_ARG,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_ctx_keeps_context_and_os_error() {
        let e = Error::io_ctx(
            "create data dir C:\\Users\\x\\AppData\\Roaming\\LittleLaw",
            std::io::Error::from_raw_os_error(5),
        );
        assert_eq!(e.code(), LLCORE_ERR_IO);
        let text = e.to_string();
        assert!(text.contains("create data dir"), "{text}");
        assert!(text.contains("os error 5"), "{text}");
    }

    #[test]
    fn last_error_message_roundtrip_and_probe() {
        clear_last_error();
        let mut len = 99usize;
        let rc = unsafe { llcore_last_error_message(std::ptr::null_mut(), 0, &mut len) };
        assert_eq!((rc, len), (LLCORE_OK, 0));

        set_last_error("io error: write identity.key.tmp: Access is denied. (os error 5)");
        // 探长:缓冲不足回 -6 + 所需长度,不写出。
        let mut need = 0usize;
        let rc = unsafe { llcore_last_error_message(std::ptr::null_mut(), 0, &mut need) };
        assert_eq!(rc, LLCORE_ERR_BUFFER);
        assert!(need > 0);
        let mut buf = vec![0u8; need];
        let mut len = 0usize;
        let rc =
            unsafe { llcore_last_error_message(buf.as_mut_ptr(), buf.len(), &mut len) };
        assert_eq!(rc, LLCORE_OK);
        assert_eq!(
            std::str::from_utf8(&buf[..len]).unwrap(),
            "io error: write identity.key.tmp: Access is denied. (os error 5)"
        );
        clear_last_error();
        assert!(last_error_message().is_empty());
    }
}
