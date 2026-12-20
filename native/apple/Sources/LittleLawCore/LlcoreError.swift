import Foundation

/// llcore C ABI 错误码的 Swift 映射（与 llcore.h 的 LLCORE_* 一一对应）。
///
/// 约定（头文件注释）：0 成功；1 仅 verify 表示签名不匹配；
/// 负数为错误。包装层把非 0 一律抛成此错误，调用方按 case 分流，
/// 不要靠错误文案字符串判断。
public enum LlcoreError: Error, Equatable, Sendable {
    /// LLCORE_INVALID_SIGNATURE (1)：验签不匹配，不是程序错误。
    case invalidSignature
    /// LLCORE_ERR_ARG (-1)：空指针/长度/参数无效。多半是包装层或
    /// 上层 JSON 字段拼错，属编程错误，应修代码而非重试。
    case invalidArgument
    /// LLCORE_ERR_AUTH (-2)：GCM 认证失败（数据被篡改或口令错）。
    case authenticationFailed
    /// LLCORE_ERR_IO (-3)：IO / 随机源失败。
    case ioFailure
    /// LLCORE_ERR_KEY (-4)：私钥标量或公钥点无效。
    case invalidKey
    /// LLCORE_ERR_FORMAT (-5)：格式/解析无效、版本不支持。
    case invalidFormat
    /// LLCORE_ERR_BUFFER (-6)：输出缓冲不足。正常路径下包装层内部
    /// 探长重试消化此码；漏到上层说明重试后仍不足，属包装层 bug。
    case bufferTooSmall(needed: Int)
    /// LLCORE_ERR_STORE (-7)：store 数据库错误（SQLite、对端不存在等）。
    case storeFailure
    /// 未知错误码（内核升 ABI 后新增码时落到这里，保留原值便于排查）。
    case unknown(code: Int32)
    /// 引擎已 close 后再调用（Swift 侧状态错误，不进 C ABI）。
    case engineClosed
    /// ABI 版本与包装层期望不一致。
    case abiMismatch(expected: UInt32, actual: UInt32)
    /// 结果 JSON 解析失败（内核返回了非 JSON 或形状不符）。
    case malformedResult(String)

    /// 由 C ABI 返回码构造；0（成功）返回 nil。
    /// - Parameter needed: ERR_BUFFER 时 *out_len 回写的所需长度。
    public init?(code: Int32, needed: Int = 0) {
        switch code {
        case 0: return nil
        case 1: self = .invalidSignature
        case -1: self = .invalidArgument
        case -2: self = .authenticationFailed
        case -3: self = .ioFailure
        case -4: self = .invalidKey
        case -5: self = .invalidFormat
        case -6: self = .bufferTooSmall(needed: needed)
        case -7: self = .storeFailure
        default: self = .unknown(code: code)
        }
    }

    /// 面向用户的简短说明。详细原因（哪一层、为什么）由调用方结合
    /// 方法名与上下文补充，不要只把这句抛给用户就完事。
    public var userMessage: String {
        switch self {
        case .invalidSignature: return "签名验证不通过"
        case .invalidArgument: return "参数无效（内部错误）"
        case .authenticationFailed: return "解密认证失败，数据可能被篡改或口令错误"
        case .ioFailure: return "读写失败"
        case .invalidKey: return "密钥无效"
        case .invalidFormat: return "数据格式无效或版本不支持"
        case .bufferTooSmall: return "内部缓冲不足（内部错误）"
        case .storeFailure: return "本地数据存储出错"
        case .unknown(let code): return "内核未知错误（码 \(code)）"
        case .engineClosed: return "引擎已关闭"
        case .abiMismatch(let expected, let actual):
            return "内核 ABI 版本不匹配（期望 \(expected)，实际 \(actual)）"
        case .malformedResult: return "内核返回数据无法解析（内部错误）"
        }
    }
}
