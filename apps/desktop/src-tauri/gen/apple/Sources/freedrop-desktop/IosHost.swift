// The UIKit side of FreeDrop on iOS and iPadOS. Rust calls in through `hostCall` (installed by
// `freedrop_ios_install`, which main.mm runs before the Tauri app starts); Swift reports app
// life-cycle and clipboard news through `freedrop_ios_event`. The kinds are listed in
// src-tauri/src/ios.rs.
//
// Nothing here blocks on the main thread: Rust may call from any thread, including while the
// main thread waits for Rust, so UIKit work is queued with `DispatchQueue.main.async`.

import NetworkExtension
import UIKit
import UniformTypeIdentifiers
import UserNotifications

/// Shared with the share extension (ShareExtension/ShareViewController.swift).
let freedropAppGroup = "group.app.freedrop.ios"

/// Marks pasteboard content written by FreeDrop, so it is never sent back.
private let ownPasteboardType = "app.freedrop.ios.own"
/// How long remote clipboard content stays on the pasteboard (the core's offers live as long).
private let pasteboardLifetime: TimeInterval = 120
private let lastChangeKey = "freedrop.pasteboard.changeCount"

private enum Host {
    static var backgroundTask: UIBackgroundTaskIdentifier = .invalid
    static var watchingClipboard = false
    static var clipboardTimer: Timer?
    /// `changeCount` after FreeDrop's own last write.
    static var ownChange = -1
    static var askedForNotifications = false
    static var joinedSsid: String?

    // MARK: calls from Rust

    static func handle(_ kind: String, _ payload: String) -> String {
        switch kind {
        case "device.name":
            return UIDevice.current.name
        case "ui.take_share":
            return takeShare()
        case "ui.open_received":
            openInFiles(payload)
            return ""
        case "ui.open_settings":
            DispatchQueue.main.async {
                if let url = URL(string: UIApplication.openSettingsURLString) {
                    UIApplication.shared.open(url)
                }
            }
            return ""
        case "bg.begin":
            DispatchQueue.main.async(execute: beginBackgroundTask)
            return ""
        case "bg.end":
            DispatchQueue.main.async(execute: endBackgroundTask)
            return ""
        case "notify":
            notify(payload)
            return ""
        case "clip.watch":
            let on = payload == "1"
            DispatchQueue.main.async {
                watchingClipboard = on
                updateClipboardTimer()
            }
            return ""
        case "clip.set_text":
            DispatchQueue.main.async { putOnPasteboard([UTType.utf8PlainText.identifier: payload]) }
            return ""
        case "clip.set_image":
            // The bytes come over the network: fetch them off the main thread.
            DispatchQueue.global(qos: .userInitiated).async {
                guard let png = fetchClipboardImage(payload) else { return }
                DispatchQueue.main.async { putOnPasteboard([UTType.png.identifier: png]) }
            }
            return ""
        case "clip.clear":
            DispatchQueue.main.async {
                let board = UIPasteboard.general
                if board.changeCount == ownChange || board.contains(pasteboardTypes: [ownPasteboardType]) {
                    board.items = []
                }
            }
            return ""
        case "wifi.join":
            return joinWifi(payload)
        case "wifi.release":
            if let ssid = joinedSsid {
                NEHotspotConfigurationManager.shared.removeConfiguration(forSSID: ssid)
                joinedSsid = nil
            }
            return ""
        default:
            return "error:unknown request \(kind)"
        }
    }

    // MARK: life cycle

    static func install() {
        let center = NotificationCenter.default
        center.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { _ in
            send("foreground")
            if hasPendingShare() {
                send("share")
            }
            askForNotificationsOnce()
            updateClipboardTimer()
            checkPasteboard()
        }
        center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { _ in
            send("background")
            updateClipboardTimer()
        }
    }

    static func send(_ kind: String, _ payload: String = "") {
        kind.withCString { k in payload.withCString { p in freedrop_ios_event(k, p) } }
    }

    // MARK: background time while transfers run

    static func beginBackgroundTask() {
        guard backgroundTask == .invalid else { return }
        backgroundTask = UIApplication.shared.beginBackgroundTask(withName: "FreeDrop transfer") {
            endBackgroundTask()
        }
    }

    static func endBackgroundTask() {
        guard backgroundTask != .invalid else { return }
        UIApplication.shared.endBackgroundTask(backgroundTask)
        backgroundTask = .invalid
    }

    // MARK: notifications

    static func askForNotificationsOnce() {
        guard !askedForNotifications else { return }
        askedForNotifications = true
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { _, _ in }
    }

    static func notify(_ json: String) {
        guard let data = json.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: String]
        else { return }
        DispatchQueue.main.async {
            // In front, the app shows it itself.
            guard UIApplication.shared.applicationState != .active else { return }
            let content = UNMutableNotificationContent()
            content.title = object["title"] ?? "FreeDrop"
            content.body = object["body"] ?? ""
            content.sound = .default
            let request = UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: nil)
            UNUserNotificationCenter.current().add(request)
        }
    }

    // MARK: received files

    /// Opens the Files app on `folder` (inside the app's Documents, which Files shows because of
    /// `UIFileSharingEnabled` / `LSSupportsOpeningDocumentsInPlace`).
    static func openInFiles(_ folder: String) {
        guard let path = folder.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed),
              let url = URL(string: "shareddocuments://" + path)
        else { return }
        DispatchQueue.main.async { UIApplication.shared.open(url) }
    }

    // MARK: share extension hand-over

    static func container() -> URL? {
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: freedropAppGroup)
    }

    static func pendingShares() -> [URL] {
        guard let inbox = container()?.appendingPathComponent("Inbox", isDirectory: true),
              let entries = try? FileManager.default.contentsOfDirectory(
                at: inbox, includingPropertiesForKeys: [.creationDateKey], options: [.skipsHiddenFiles])
        else { return [] }
        return entries
            .filter { FileManager.default.fileExists(atPath: $0.appendingPathComponent("share.json").path) }
            .sorted { a, b in
                let da = (try? a.resourceValues(forKeys: [.creationDateKey]).creationDate) ?? .distantPast
                let db = (try? b.resourceValues(forKeys: [.creationDateKey]).creationDate) ?? .distantPast
                return da < db
            }
    }

    static func hasPendingShare() -> Bool {
        !pendingShares().isEmpty
    }

    /// The oldest item the share extension left, as the UI's `PendingShare` JSON, moved out of the
    /// inbox so it is handed over once. Items taken more than a day ago are deleted.
    static func takeShare() -> String {
        guard let container = container(), let entry = pendingShares().first else { return "" }
        let fm = FileManager.default
        let taken = container.appendingPathComponent("Taken", isDirectory: true)
        try? fm.createDirectory(at: taken, withIntermediateDirectories: true)
        if let old = try? fm.contentsOfDirectory(at: taken, includingPropertiesForKeys: [.creationDateKey]) {
            for item in old {
                let created = (try? item.resourceValues(forKeys: [.creationDateKey]).creationDate) ?? .distantPast
                if created < Date().addingTimeInterval(-86_400) {
                    try? fm.removeItem(at: item)
                }
            }
        }
        let target = taken.appendingPathComponent(entry.lastPathComponent, isDirectory: true)
        do {
            try fm.moveItem(at: entry, to: target)
        } catch {
            return ""
        }
        guard let data = try? Data(contentsOf: target.appendingPathComponent("share.json")),
              let manifest = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        else { return "" }
        let files = (manifest["files"] as? [[String: Any]] ?? []).compactMap { file -> [String: Any]? in
            guard let name = file["file"] as? String else { return nil }
            let url = target.appendingPathComponent(name)
            let size = (try? fm.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value ?? -1
            return [
                "uri": url.path,
                "name": file["name"] as? String ?? name,
                "size": size,
                "mime": file["mime"] as? String ?? "application/octet-stream",
            ]
        }
        let text: Any = (manifest["text"] as? String).map { $0 as Any } ?? NSNull()
        let share: [String: Any] = ["text": text, "files": files]
        guard let json = try? JSONSerialization.data(withJSONObject: share) else { return "" }
        return String(data: json, encoding: .utf8) ?? ""
    }

    // MARK: direct links

    /// Joins the network another device hosts for this one (src-tauri/src/ios.rs, `IosLink`).
    /// Blocks until iOS answers; Rust calls it off the main thread. Needs the Hotspot
    /// Configuration capability; iOS asks the user before joining.
    static func joinWifi(_ json: String) -> String {
        guard let data = json.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let ssid = object["ssid"] as? String, let passphrase = object["passphrase"] as? String
        else { return "error:bad request" }
        let configuration = NEHotspotConfiguration(ssid: ssid, passphrase: passphrase, isWEP: false)
        // Not remembered: the network only exists for this transfer.
        configuration.joinOnce = true
        let done = DispatchSemaphore(value: 0)
        var failure: Error?
        NEHotspotConfigurationManager.shared.apply(configuration) { error in
            failure = error
            done.signal()
        }
        guard done.wait(timeout: .now() + 60) == .success else { return "error:no answer from iOS" }
        if let error = failure as NSError?,
           !(error.domain == NEHotspotConfigurationErrorDomain
             && error.code == NEHotspotConfigurationError.alreadyAssociated.rawValue) {
            return "error:" + error.localizedDescription
        }
        joinedSsid = ssid
        return ""
    }

    // MARK: clipboard

    static func putOnPasteboard(_ item: [String: Any]) {
        var marked = item
        marked[ownPasteboardType] = Data()
        UIPasteboard.general.setItems(
            [marked], options: [.expirationDate: Date().addingTimeInterval(pasteboardLifetime)])
        ownChange = UIPasteboard.general.changeCount
        UserDefaults.standard.set(ownChange, forKey: lastChangeKey)
    }

    static func fetchClipboardImage(_ token: String) -> Data? {
        var length = 0
        guard let bytes = token.withCString({ freedrop_ios_clipboard_image($0, &length) }) else { return nil }
        let data = Data(bytes: bytes, count: length)
        freedrop_ios_free_bytes(bytes, length)
        return data
    }

    static func updateClipboardTimer() {
        let active = UIApplication.shared.applicationState == .active
        if watchingClipboard && active {
            if clipboardTimer == nil {
                clipboardTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { _ in checkPasteboard() }
            }
        } else {
            clipboardTimer?.invalidate()
            clipboardTimer = nil
        }
    }

    /// Something new on the pasteboard since FreeDrop last looked (also while it was not
    /// running): offer it to the paired devices. Reading it makes iOS ask the user unless they
    /// allowed pasting from other apps for FreeDrop in Settings; only text is taken.
    static func checkPasteboard() {
        guard watchingClipboard, UIApplication.shared.applicationState == .active else { return }
        let board = UIPasteboard.general
        let change = board.changeCount
        let defaults = UserDefaults.standard
        // The first time, only note where the pasteboard stands: what was copied before sharing
        // was switched on is not sent.
        let firstLook = defaults.object(forKey: lastChangeKey) == nil
        guard firstLook || defaults.integer(forKey: lastChangeKey) != change else { return }
        defaults.set(change, forKey: lastChangeKey)
        guard !firstLook else { return }
        guard change != ownChange, !board.contains(pasteboardTypes: [ownPasteboardType]), board.hasStrings,
              let text = board.string, !text.isEmpty
        else { return }
        send("clip.text", text)
    }
}

// MARK: C entry points

private let hostCall: @convention(c) (UnsafePointer<CChar>?, UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>? = {
    kind, payload in
    let kind = kind.map { String(cString: $0) } ?? ""
    let payload = payload.map { String(cString: $0) } ?? ""
    return strdup(Host.handle(kind, payload))
}

private let hostFree: @convention(c) (UnsafeMutablePointer<CChar>?) -> Void = { text in
    free(text)
}

/// Called from main.mm before the Tauri app starts.
@_cdecl("freedrop_ios_install")
public func freedropIosInstall() {
    freedrop_ios_set_host(hostCall, hostFree)
    Host.install()
}
