import Foundation
#if os(macOS)
import Security
#endif

/// 系统信任锚根证书的 PEM 整包，供内核 wss 中转校验注入
/// （transport.rendezvousRootCertsPem）。
///
/// 内核 rustls 不带 webpki 根、只认注入的 PEM / 系统 CA 文件 /
/// 内嵌 Mozilla 根集兜底。macOS 用 SecTrustCopyAnchorCertificates
/// 取系统信任锚——与 Safari/URLSession 同一份根，随系统更新，
/// 不打包过期证书。该 API 仅 macOS 有，iOS 无此接口（CI 实证
/// 编译报错），iOS 返回 nil，内核走内嵌根集兜底真校验。
enum SystemRootCerts {
    /// 全量 PEM；取不到为 nil，config 里省略该字段，
    /// 内核依次走系统 CA 文件、内嵌根集，不假装。
    /// static let 懒加载且线程安全，整包百余张证书只拼一次。
    static let pem: String? = {
        #if os(macOS)
        var anchors: CFArray?
        guard SecTrustCopyAnchorCertificates(&anchors) == errSecSuccess,
              let certs = anchors as? [SecCertificate],
              !certs.isEmpty else {
            return nil
        }
        var out = ""
        out.reserveCapacity(certs.count * 1600)
        for cert in certs {
            let der = SecCertificateCopyData(cert) as Data
            out += "-----BEGIN CERTIFICATE-----\n"
            let b64 = der.base64EncodedString()
            var index = b64.startIndex
            while index < b64.endIndex {
                let next = b64.index(index, offsetBy: 64, limitedBy: b64.endIndex)
                    ?? b64.endIndex
                out += b64[index..<next]
                out += "\n"
                index = next
            }
            out += "-----END CERTIFICATE-----\n"
        }
        return out
        #else
        return nil
        #endif
    }()
}
