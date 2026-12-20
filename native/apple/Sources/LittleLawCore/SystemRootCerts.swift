import Foundation
import Security

/// 系统信任锚根证书的 PEM 整包，供内核 wss 中转校验注入
/// （transport.rendezvousRootCertsPem）。
///
/// 内核 rustls 不带 webpki 根、只认注入的 PEM 或系统 CA 文件；
/// iOS 没有可读的 CA 文件路径，不注入则 wss 中转必然连不上
/// （macOS 靠 /etc/ssl/cert.pem 兜底，iOS 无此文件）。
/// 这里用 SecTrustCopyAnchorCertificates 取系统信任锚——与
/// Safari/URLSession 同一份根，随系统更新，不打包过期证书。
enum SystemRootCerts {
    /// 全量 PEM；取不到（极端情况）为 nil，config 里省略该
    /// 字段，让内核走系统 CA 文件兜底并如实报错，不假装。
    /// static let 懒加载且线程安全，整包约百余张证书只拼一次。
    static let pem: String? = {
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
    }()
}
