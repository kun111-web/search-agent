import AppKit
import WebKit

private struct Failure: Error {
    let message: String
    init(_ message: String) { self.message = message }
}

private func check(_ condition: Bool, _ message: String) throws {
    if !condition { throw Failure(message) }
}

private func rejected(_ label: String, _ body: () throws -> Void) throws {
    do { try body() } catch { return }
    throw Failure("Unexpected acceptance: \(label)")
}

private func storageChecks(_ root: URL) throws {
    let fm = FileManager.default
    let directory = root.appendingPathComponent("staging")
    let pdf = try Data(contentsOf: root.appendingPathComponent("fixture.pdf"))
    let word = try Data(contentsOf: root.appendingPathComponent("fixture.docx"))
    let first = DownloadStage(directory: directory, suggested: "../../paper.pdf")
    try first.prepare()
    let file = try first.publish(pdf: pdf)
    try check(file.lastPathComponent == "paper.pdf", "Unsafe path")
    try first.checkForOpening(file)
    let second = DownloadStage(directory: directory, suggested: "paper.pdf")
    try second.prepare()
    let duplicate = try second.publish(pdf: pdf)
    try check(duplicate.lastPathComponent == "paper (1).pdf", "Name collision")
    for (name, bytes) in [
        ("fake.pdf", Data("<html>Sign in</html>".utf8)),
        ("broken.pdf", Data("%PDF-1.4\njunk\n%%EOF".utf8)),
        ("other.xlsx", word), ("truncated.docx", Data(word.prefix(55))),
        ("fake.doc", Data("MZ".utf8)), ("fake.xls", Data("HTML".utf8)),
        ("fake.pptx", Data([80,75,3,4,0,0])),
    ] {
        let stage = DownloadStage(directory: directory, suggested: name)
        try stage.prepare()
        try bytes.write(to: stage.path)
        try rejected(name) { _ = try stage.publish() }
    }
    let app = DownloadStage(directory: directory, suggested: "tool.command")
    try check(!app.canOpen && app.ext == "bin", "Executable target")
    let link = DownloadStage(directory: directory, suggested: "redirect.pdf")
    try link.prepare()
    try fm.createSymbolicLink(at: link.path, withDestinationURL: file)
    try rejected("symlink payload") { _ = try link.publish() }
    let alias = root.appendingPathComponent("alias")
    try fm.createSymbolicLink(at: alias, withDestinationURL: directory)
    try rejected("symlink directory") {
        try DownloadStage(directory: alias, suggested: "paper.pdf").prepare()
    }
    try check(try Data(contentsOf: file) == pdf, "Existing document modified")
    try check(try fm.contentsOfDirectory(atPath: directory.path).count == 2, "Staging leak")
    try fm.removeItem(at: duplicate)
    try fm.createSymbolicLink(at: duplicate, withDestinationURL: file)
    try rejected("changed before open") { try second.checkForOpening(duplicate) }
    print("PASS file validation, collisions, symlinks and staging")
}

@MainActor
private final class Browser: NSObject, WKNavigationDelegate, WKUIDelegate {
    let root: URL
    let directory: URL
    let downloads: Downloads
    let window: NSWindow
    var pages: [DownloadWebView] = []
    var events: [String] = []
    var completions = 0

    init(root: URL) {
        self.root = root
        directory = root.appendingPathComponent("files")
        downloads = Downloads(directory: directory, interactive: false)
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 800, height: 600), styleMask: [.borderless],
                          backing: .buffered, defer: false)
        super.init()
        window.isReleasedWhenClosed = false
        downloads.notice = { [weak self] kind, message in
            self?.events.append(kind)
            print("Download test", kind, message)
        }
        downloads.settled = { [weak self] _ in self?.completions += 1 }
    }

    func makeView(_ config: WKWebViewConfiguration) -> DownloadWebView {
        let web = DownloadWebView(frame: NSRect(x: 0, y: 0, width: 800, height: 600), configuration: config)
        web.downloads = downloads
        web.navigationDelegate = self
        web.uiDelegate = self
        window.contentView?.addSubview(web)
        pages.append(web)
        return web
    }

    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        makeView(configuration)
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void) {
        let url = action.request.url
        let permitted = url?.host == "127.0.0.1" || url?.scheme == "blob" || url?.absoluteString == "about:blank"
        decisionHandler(!permitted ? .cancel : downloads.shouldDownload(action) ? .download : .allow)
    }

    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse,
                 decisionHandler: @escaping @MainActor @Sendable (WKNavigationResponsePolicy) -> Void) {
        decisionHandler(downloads.shouldDownload(response) ? .download : .allow)
    }

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        downloads.track(download, in: webView)
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        downloads.track(download, in: webView)
    }

    func waitFor(_ label: String, _ condition: () throws -> Bool) async throws {
        let deadline = ProcessInfo.processInfo.systemUptime + 12
        while try !condition() {
            if ProcessInfo.processInfo.systemUptime > deadline { throw Failure("Timed out: " + label) }
            try await Task.sleep(nanoseconds: 40_000_000)
        }
    }

    func files() throws -> Set<String> {
        Set(try FileManager.default.contentsOfDirectory(atPath: directory.path))
    }

    func run(port: Int) async throws {
        defer {
            downloads.shutdown()
            for web in pages { web.stopLoading(); web.removeFromSuperview() }
            window.close()
        }
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.preferences.javaScriptCanOpenWindowsAutomatically = true
        let web = makeView(config)
        let portal = URL(string: "http://127.0.0.1:\(port)/")!
        web.load(URLRequest(url: portal))
        try await waitFor("portal") { web.title == "Export test" && !web.isLoading }
        let isolated = try await web.evaluateJavaScript("""
            typeof globalThis.saveLink === 'undefined' && !globalThis.webkit?.messageHandlers?.linkHit
            """)
        try check(isolated as? Bool == true, "Context handler visible to page")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        for name in ["export", "inline", "menu", "redirect", "popup", "post", "docx", "xlsx", "pptx", "blob", "fake", "error"] {
            let before = try files()
            events.removeAll()
            let count = completions
            switch name {
            case "export": downloads.exportPDF(web)
            case "menu": downloads.request(web)
            default:
                if name == "blob" {
                    // The overload with an optional completion block returns Void.
                    // Await its explicit reply before checking that fetch stayed in the page.
                    let ready: Bool = try await withCheckedThrowingContinuation { reply in
                        web.callAsyncJavaScript("""
                            const response = await fetch('/reader');
                            if (!response.ok) return false;
                            const blob = await response.blob();
                            document.getElementById('blob').href = URL.createObjectURL(blob);
                            return blob.size > 0;
                            """, arguments: [:], in: nil, in: .page) { result in
                            reply.resume(with: result.map { $0 as? Bool == true })
                        }
                    }
                    try check(ready && events.isEmpty, "Fetch hijacked")
                }
                _ = try await web.evaluateJavaScript("document.getElementById('\(name)').click(); true")
            }
            try await waitFor(name) { self.events.contains("error") || self.events.contains("completed") }
            try await waitFor("cleanup " + name) {
                try self.downloads.idle && !self.files().contains(where: { $0.hasPrefix(".sa-") })
            }
            let after = try files()
            if name == "fake" || name == "error" {
                try check(events.last == "error" && after == before, "Unsafe file accepted: " + name)
                continue
            }
            try check(events.last == "completed" && completions == count + 1, "No completion for " + name)
            let added = after.subtracting(before)
            try check(added.count == 1 && before.isSubset(of: after), "Wrong number of files for " + name)
            let saved = directory.appendingPathComponent(added.first!)
            let ext = ["docx", "xlsx", "pptx"].contains(name) ? name : "pdf"
            try check(saved.pathExtension == ext, "Wrong extension for " + name)
            let bytes = try Data(contentsOf: saved)
            if name == "export" {
                let rendered = CGPDFDocument(saved as CFURL)
                try check((rendered?.numberOfPages ?? 0) > 0, "Export is unreadable")
            } else {
                try check(try Data(contentsOf: root.appendingPathComponent("fixture." + ext)) == bytes, "Bytes changed: " + name)
            }
            try check(web.url == portal && web.title == "Export test", "Lost original page for " + name)
        }
        try check(pages.count >= 3, "Expected real new windows")
        for quit in [false, true] {
            let before = try files()
            events.removeAll()
            _ = try await web.evaluateJavaScript("document.getElementById('slow').click(); true")
            try await waitFor("active download") {
                try self.downloads.busy(web) && self.files().contains(where: { $0.hasPrefix(".sa-") })
            }
            if quit { downloads.shutdown() } else { downloads.cancel(web) }
            try await waitFor("cancelled cleanup") { try self.downloads.idle && self.files() == before }
            try check(quit || events.last == "error", "Missing cancellation notice")
        }
        print("PASS hidden WebKit: export, inline, menu, popup, POST, Office, blob, denial, cancel and shutdown")
    }
}

@main
private struct DownloadTests {
    @MainActor static func main() {
        let args = CommandLine.arguments
        guard args.count == 3, let port = Int(args[2]), (1...65535).contains(port) else { exit(2) }
        let root = URL(fileURLWithPath: args[1], isDirectory: true)
        guard root.lastPathComponent.hasPrefix("search-agent-files-"),
              root.deletingLastPathComponent().resolvingSymlinksInPath().path ==
                FileManager.default.temporaryDirectory.resolvingSymlinksInPath().path else { exit(2) }
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        Task { @MainActor in
            do {
                try storageChecks(root)
                try await Browser(root: root).run(port: port)
                exit(0)
            } catch {
                print("FAIL downloads:", error)
                exit(1)
            }
        }
        app.run()
    }
}
