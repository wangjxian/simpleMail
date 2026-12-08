import Foundation
import SimpleMailCore
import UserNotifications

final class NotificationBridge: NSObject, SystemNotificationBridge, UNUserNotificationCenterDelegate {
    static let shared = NotificationBridge()
    typealias Route = @MainActor @Sendable (String, Int64, Bool) -> Void
    @MainActor private var open: Route?
    @MainActor private var pending: [(String, Int64, Bool)] = []

    @MainActor
    func routeClicks(to open: @escaping Route) {
        self.open = open
        let clicks = pending
        pending.removeAll()
        for (account, message, outbox) in clicks { open(account, message, outbox) }
    }

    @MainActor
    private func route(_ account: String, _ message: Int64, _ outbox: Bool) {
        if let open { open(account, message, outbox) }
        else { pending.append((account, message, outbox)) }
    }

    static func authorize() async throws -> Bool {
        try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge])
    }

    func localMinute() -> UInt16 {
        let time = Calendar.current.dateComponents([.hour, .minute], from: Date())
        return UInt16((time.hour ?? 0) * 60 + (time.minute ?? 0))
    }

    func deliverNotification(notification: FfiSystemNotification) throws {
        let content = UNMutableNotificationContent()
        content.title = notification.isOutboxFailure ? "邮件发送失败" : notification.title
        content.body = notification.body
        content.sound = .default
        content.threadIdentifier = notification.accountId
        content.userInfo = ["accountId": notification.accountId, "messageId": notification.messageId, "outbox": notification.isOutboxFailure]
        let request = UNNotificationRequest(identifier: "\(notification.accountId):\(notification.isOutboxFailure):\(notification.messageId)", content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request, withCompletionHandler: nil)
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        let info = response.notification.request.content.userInfo
        guard let account = info["accountId"] as? String, let message = info["messageId"] as? Int64 else { return }
        await route(account, message, info["outbox"] as? Bool ?? false)
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }
}
