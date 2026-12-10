import SimpleMailCore

struct PhoneSyncFeedback {
    private(set) var status: FfiSyncStatus?
    var error: String?

    mutating func update(_ status: FfiSyncStatus) {
        self.status = status
        if status == .idle || status == .paused { error = nil }
    }

    var issue: String? {
        switch status {
        case .syncing, .idle: nil
        case .backingOff: error ?? "暂时无法同步。邮件核心会稍后重试。"
        case .authRequired: error ?? "请重新验证此邮箱的登录授权。"
        case .paused: "此邮箱的同步已暂停。"
        case nil: error
        }
    }
}
