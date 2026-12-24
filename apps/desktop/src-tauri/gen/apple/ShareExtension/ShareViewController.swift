// "FreeDrop" in the system share sheet. The extension cannot run the FreeDrop core (it has
// little memory and no device list), so it only hands over: it copies what was shared into the
// app group container (Inbox/<id>/ with a share.json), tells the user to open FreeDrop, and
// posts a notification that opens it. The app picks the item up when it comes to the front
// (IosHost.swift, `ui.take_share`) and shows it like a share on Android: tap a device to send.

import UIKit
import UniformTypeIdentifiers
import UserNotifications

private let appGroup = "group.app.freedrop.ios"

@objc(ShareViewController)
final class ShareViewController: UIViewController {
    private let label = UILabel()
    private let button = UIButton(type: .system)

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
        label.numberOfLines = 0
        label.textAlignment = .center
        label.font = .preferredFont(forTextStyle: .body)
        label.text = text("Adding to FreeDrop…", "正在交给 FreeDrop…")
        button.setTitle(text("Done", "完成"), for: .normal)
        button.titleLabel?.font = .preferredFont(forTextStyle: .headline)
        button.isHidden = true
        button.addTarget(self, action: #selector(done), for: .touchUpInside)
        let stack = UIStackView(arrangedSubviews: [label, button])
        stack.axis = .vertical
        stack.spacing = 20
        stack.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.centerYAnchor.constraint(equalTo: view.centerYAnchor),
            stack.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor),
        ])
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        Task { await collect() }
    }

    @objc private func done() {
        extensionContext?.completeRequest(returningItems: nil)
    }

    private func finish(_ message: String) {
        label.text = message
        button.isHidden = false
    }

    private func text(_ en: String, _ zh: String) -> String {
        Locale.preferredLanguages.first?.hasPrefix("zh") == true ? zh : en
    }

    @MainActor
    private func collect() async {
        let fm = FileManager.default
        guard let container = fm.containerURL(forSecurityApplicationGroupIdentifier: appGroup) else {
            // Only a signed build with the app group can hand anything over.
            finish(text("This FreeDrop build cannot receive shares (no app group).",
                        "这个 FreeDrop 版本不能接收分享（没有 App Group）。"))
            return
        }
        let id = UUID().uuidString
        let inbox = container.appendingPathComponent("Inbox", isDirectory: true)
        // Built under a hidden name and renamed when complete, so the app never sees half of it.
        let partial = inbox.appendingPathComponent("." + id, isDirectory: true)
        do {
            try fm.createDirectory(at: partial, withIntermediateDirectories: true)
        } catch {
            finish(error.localizedDescription)
            return
        }

        var files: [[String: String]] = []
        var texts: [String] = []
        let items = extensionContext?.inputItems as? [NSExtensionItem] ?? []
        for provider in items.flatMap({ $0.attachments ?? [] }) {
            if let type = fileType(of: provider) {
                if let file = await copyFile(provider, type: type, into: partial, index: files.count) {
                    files.append(file)
                }
            } else if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier),
                      let url = await loadURL(provider) {
                texts.append(url.absoluteString)
            } else if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier),
                      let string = await loadText(provider) {
                texts.append(string)
            }
        }
        if files.isEmpty && texts.isEmpty {
            try? fm.removeItem(at: partial)
            finish(text("Nothing FreeDrop can send was shared.", "分享的内容 FreeDrop 发送不了。"))
            return
        }
        var manifest: [String: Any] = ["files": files]
        // Files win; text alone is sent as text.
        if files.isEmpty {
            manifest["text"] = texts.joined(separator: "\n")
        }
        do {
            let data = try JSONSerialization.data(withJSONObject: manifest)
            try data.write(to: partial.appendingPathComponent("share.json"))
            try fm.moveItem(at: partial, to: inbox.appendingPathComponent(id, isDirectory: true))
        } catch {
            try? fm.removeItem(at: partial)
            finish(error.localizedDescription)
            return
        }
        postNotification()
        finish(text("Open FreeDrop and tap a device to send.", "打开 FreeDrop，点一下设备就能发送。"))
    }

    /// A file-like representation (anything but plain text and web links).
    private func fileType(of provider: NSItemProvider) -> String? {
        let types = provider.registeredTypeIdentifiers.compactMap { UTType($0) }
        if types.contains(where: { $0.conforms(to: .fileURL) }) {
            return types.first { $0.conforms(to: .data) && !$0.conforms(to: .plainText) }?.identifier
                ?? UTType.data.identifier
        }
        return types.first { type in
            type.conforms(to: .data) && !type.conforms(to: .plainText) && !type.conforms(to: .url)
        }?.identifier
    }

    private func copyFile(_ provider: NSItemProvider, type: String, into dir: URL, index: Int) async -> [String: String]? {
        await withCheckedContinuation { continuation in
            provider.loadFileRepresentation(forTypeIdentifier: type) { url, _ in
                // The file only exists until this handler returns: copy it now.
                guard let url else {
                    continuation.resume(returning: nil)
                    return
                }
                let name = provider.suggestedName.flatMap { suggested -> String? in
                    let ext = url.pathExtension
                    return ext.isEmpty || suggested.hasSuffix("." + ext) ? suggested : suggested + "." + ext
                } ?? url.lastPathComponent
                // Numbered sub-folders keep equal names apart.
                let folder = dir.appendingPathComponent(String(index), isDirectory: true)
                let target = folder.appendingPathComponent(name)
                do {
                    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
                    try FileManager.default.copyItem(at: url, to: target)
                } catch {
                    continuation.resume(returning: nil)
                    return
                }
                let mime = UTType(type)?.preferredMIMEType ?? "application/octet-stream"
                continuation.resume(returning: ["file": "\(index)/\(name)", "name": name, "mime": mime])
            }
        }
    }

    private func loadURL(_ provider: NSItemProvider) async -> URL? {
        await withCheckedContinuation { continuation in
            provider.loadItem(forTypeIdentifier: UTType.url.identifier) { item, _ in
                continuation.resume(returning: item as? URL)
            }
        }
    }

    private func loadText(_ provider: NSItemProvider) async -> String? {
        await withCheckedContinuation { continuation in
            provider.loadItem(forTypeIdentifier: UTType.plainText.identifier) { item, _ in
                if let string = item as? String {
                    continuation.resume(returning: string)
                } else if let data = item as? Data {
                    continuation.resume(returning: String(data: data, encoding: .utf8))
                } else {
                    continuation.resume(returning: nil)
                }
            }
        }
    }

    /// Tapping it opens FreeDrop (when the user allowed FreeDrop's notifications).
    private func postNotification() {
        let content = UNMutableNotificationContent()
        content.title = "FreeDrop"
        content.body = text("Tap to choose where to send it.", "点这里选择发给哪台设备。")
        let request = UNNotificationRequest(identifier: "freedrop.share", content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request)
    }
}
