import CoreServices
import Darwin
import Foundation

enum QuarantineHelper {
    static func apply(to url: URL) throws {
        let path = url.path
        let name = "com.apple.quarantine"
        if getxattr(path, name, nil, 0, 0, XATTR_NOFOLLOW) >= 0 { return }
        let readError = errno
        guard readError == ENOATTR else { throw AppError("无法检查附件隔离属性（\(readError)）") }

        guard try url.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile == true else {
            throw AppError("只能为普通附件文件设置隔离属性")
        }
        var file = url
        var values = URLResourceValues()
        // App Sandbox can reject direct writes to the quarantine extended attribute.
        values.quarantineProperties = [kLSQuarantineTypeKey as String: kLSQuarantineTypeEmailAttachment]
        try file.setResourceValues(values)
        guard getxattr(path, name, nil, 0, 0, XATTR_NOFOLLOW) >= 0 else {
            throw AppError("无法为附件设置隔离属性（\(errno)）")
        }
    }
}
