// roam.app: the tiny macOS app that posts roam's notifications under
// roam's own name and icon (DESIGN.md §20). roam embeds it, writes it to
// ~/Applications/roam.app and signs it there; see src/notifier.rs.
//
//   roam-notify <title> <body>   post one notification (asks for permission
//                                the first time)
//   roam-notify --status         print the permission: authorized, denied,
//                                not-determined, provisional or ephemeral
//   (no arguments)               opened from Finder: ask for permission and
//                                post a test notification
//
// Exit codes: 0 posted (or status printed), 3 not allowed, 1 any other
// failure, 2 usage.

import Foundation
import UserNotifications

let notAllowed: Int32 = 3
let timeout: DispatchTime = .now() + 20

func fail(_ message: String, _ code: Int32) -> Never {
    FileHandle.standardError.write("roam-notify: \(message)\n".data(using: .utf8)!)
    exit(code)
}

func status(_ center: UNUserNotificationCenter) -> UNAuthorizationStatus {
    let done = DispatchSemaphore(value: 0)
    var result = UNAuthorizationStatus.notDetermined
    center.getNotificationSettings { settings in
        result = settings.authorizationStatus
        done.signal()
    }
    if done.wait(timeout: timeout) == .timedOut {
        fail("no answer from the notification service", 1)
    }
    return result
}

func name(_ status: UNAuthorizationStatus) -> String {
    switch status {
    case .authorized: return "authorized"
    case .denied: return "denied"
    case .notDetermined: return "not-determined"
    case .provisional: return "provisional"
    case .ephemeral: return "ephemeral"
    @unknown default: return "unknown"
    }
}

func post(_ center: UNUserNotificationCenter, title: String, body: String) {
    let done = DispatchSemaphore(value: 0)
    var failure: (String, Int32)?
    center.requestAuthorization(options: [.alert, .sound]) { granted, error in
        guard granted else {
            failure = (error.map { $0.localizedDescription } ?? "notifications are off for roam", notAllowed)
            done.signal()
            return
        }
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        let request = UNNotificationRequest(
            identifier: UUID().uuidString, content: content, trigger: nil)
        center.add(request) { error in
            if let error = error {
                let code = (error as NSError).domain == UNErrorDomain
                    && (error as NSError).code == UNError.Code.notificationsNotAllowed.rawValue
                failure = (error.localizedDescription, code ? notAllowed : 1)
            }
            done.signal()
        }
    }
    if done.wait(timeout: timeout) == .timedOut {
        fail("no answer from the notification service", 1)
    }
    if let (message, code) = failure {
        fail(message, code)
    }
}

let args = Array(CommandLine.arguments.dropFirst())
    // Finder and `open` may pass a process serial number.
    .filter { !$0.hasPrefix("-psn_") }
let center = UNUserNotificationCenter.current()

switch args.count {
case 0:
    post(center, title: "roam", body: "Notifications from roam will look like this.")
case 1 where args[0] == "--status":
    print(name(status(center)))
case 2:
    post(center, title: args[0], body: args[1])
default:
    fail("usage: roam-notify <title> <body> | --status", 2)
}
exit(0)
