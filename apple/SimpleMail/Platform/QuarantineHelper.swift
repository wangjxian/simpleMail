import Darwin
import Foundation

enum QuarantineHelper {
    static func apply(to url: URL) throws {
        let path = url.path
        let name = "com.apple.quarantine"
        if getxattr(path, name, nil, 0, 0, XATTR_NOFOLLOW) >= 0 { return }
        let readError = errno
        guard readError == ENOATTR else { throw AppError("无法检查附件隔离属性（\(readError)）") }

        let time = String(Int(Date().timeIntervalSince1970), radix: 16)
        let attribute = Array("0081;\(time);SimpleMail;".utf8)
        let status = attribute.withUnsafeBytes {
            setxattr(path, name, $0.baseAddress, $0.count, 0, XATTR_NOFOLLOW | XATTR_CREATE)
        }
        let writeError = errno
        guard getxattr(path, name, nil, 0, 0, XATTR_NOFOLLOW) >= 0 else {
            throw AppError("无法为附件设置隔离属性（\(status == 0 ? errno : writeError)）")
        }
    }
}
