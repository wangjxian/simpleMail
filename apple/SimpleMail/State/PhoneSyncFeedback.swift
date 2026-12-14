import SimpleMailCore

struct PhoneSyncFeedback {
    private(set) var status: FfiSyncStatus?
    /// Failed attempts since the last successful sync.
    private var failures = 0
    var error: String?

    mutating func update(_ status: FfiSyncStatus) {
        self.status = status
        if status == .backingOff { failures += 1 }
        if status == .idle || status == .paused {
            failures = 0
            error = nil
        }
    }

    var issue: String? {
        switch status {
        case .syncing, .idle: nil
        // One failure is usually a connection that died while the phone slept; the core's retry
        // seconds later fixes it, so only a repeated failure is worth showing.
        case .backingOff where error == nil && failures < 2: nil
        case .backingOff: error ?? "暂时无法同步。邮件核心会稍后重试。"
        case .authRequired: error ?? "请重新验证此邮箱的登录授权。"
        case .paused: "此邮箱的同步已暂停。"
        case nil: error
        }
    }
}
