@main
struct PhoneSyncFeedbackProbe {
    static func main() {
        var gmail = PhoneSyncFeedback()
        var imap = PhoneSyncFeedback()

        gmail.update(.backingOff)
        imap.update(.idle)
        precondition(gmail.issue == nil)
        gmail.update(.syncing)
        gmail.update(.backingOff)
        precondition(gmail.issue?.contains("稍后重试") == true)
        precondition(imap.issue == nil)

        var recovered = PhoneSyncFeedback()
        recovered.update(.backingOff)
        recovered.update(.idle)
        recovered.update(.backingOff)
        precondition(recovered.issue == nil)
        recovered.error = "Manual refresh failed"
        precondition(recovered.issue == "Manual refresh failed")

        gmail.error = "Gmail request rate limit exceeded (retry in 30s)"
        precondition(gmail.issue == gmail.error)
        gmail.update(.syncing)
        precondition(gmail.issue == nil)
        gmail.update(.idle)
        precondition(gmail.issue == nil && gmail.error == nil)

        imap.error = "Authorization expired"
        imap.update(.authRequired)
        precondition(imap.issue == "Authorization expired")
        imap.update(.paused)
        precondition(imap.issue == "此邮箱的同步已暂停。" && imap.error == nil)
    }
}
