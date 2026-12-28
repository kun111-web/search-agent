import AppKit
import WebKit

/// Only ordinary pages use this delegate. All tabs and their popups share
/// website data, but neither shares a content controller with a local panel.
@MainActor
final class Tab: NSObject, WKNavigationDelegate, WKUIDelegate {
    let id: String
    let web: DownloadWebView
    let frames = ProbeFrames()
    weak var desktop: Desktop?
    weak var opener: Tab?
    var title: String
    var url: String
    var ready = false
    // A history traversal can change WebKit's URL before the navigation
    // delegate is called. Keep the toolbar busy across that interval.
    private var pending = true
    var loading: Bool { pending || web.isLoading }
    var epoch = 0
    var monitoring: String?
    var returning = false
    var generation = 0
    var paused = false
    var closeWhenIdle = false
    var waiters = [Int: (Bool) -> Void]()
    var sequence = 0
    var capturePending = false
    private var observations = [NSKeyValueObservation]()
    private var navigation: WKNavigation?
    private var previous: (String, String)?
    private var committed = false
    private var crashes = [TimeInterval]()
    private var retry: DispatchWorkItem?

    init(id: String, desktop: Desktop, title: String?, url: String,
         configuration: WKWebViewConfiguration?, opener: Tab?) {
        self.id = id
        self.desktop = desktop
        self.opener = opener
        self.title = title ?? (url.isEmpty ? "新标签页" : "加载中…")
        self.url = url
        let config = configuration ?? WKWebViewConfiguration()
        if configuration == nil { config.websiteDataStore = desktop.webData }
        config.userContentController = WKUserContentController()
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        config.preferences.inactiveSchedulingPolicy = .none
        frames.install(config.userContentController)
        web = DownloadWebView(frame: .zero, configuration: config)
        super.init()
        frames.web = web
        web.downloads = desktop.downloads
        web.navigationDelegate = self
        web.uiDelegate = self
        web.allowsBackForwardNavigationGestures = true
        observations = [
            web.observe(\.title, options: [.new]) { [weak self] _, _ in
                DispatchQueue.main.async { self?.metadata() }
            },
            web.observe(\.url, options: [.new]) { [weak self] _, _ in
                DispatchQueue.main.async { self?.metadata() }
            },
            web.observe(\.isLoading, options: [.new]) { [weak self] _, _ in
                DispatchQueue.main.async {
                    self?.metadata()
                    self?.desktop?.changed(false)
                }
            },
            web.observe(\.canGoBack, options: [.new]) { [weak self] _, _ in
                DispatchQueue.main.async { self?.desktop?.changed(false) }
            },
            web.observe(\.canGoForward, options: [.new]) { [weak self] _, _ in
                DispatchQueue.main.async { self?.desktop?.changed(false) }
            }
        ]
    }

    var state: Object {
        ["id":id, "title":title, "url":url, "displayUrl":url, "favicon":"",
         "loading":loading, "isNewTab":url.isEmpty]
    }

    func close() {
        retry?.cancel()
        retry = nil
        desktop = nil
        observations.removeAll()
        epoch += 1
        generation += 1
        releaseWaiters(false)
        frames.dispose()
        web.navigationDelegate = nil
        web.uiDelegate = nil
        web.stopLoading()
        web.removeFromSuperview()
    }

    func home() {
        resetFailures()
        begin(web.loadHTMLString(query("html","newtab")!, baseURL: nil))
    }

    @discardableResult
    func load(_ address: String) -> Bool {
        guard webpage(address), let target = URL(string: address) else { return false }
        return begin(web.load(URLRequest(url: target)))
    }

    private func metadata() {
        guard let desktop, ready || committed, !ready || !web.isLoading else { return }
        let raw = web.url?.absoluteString ?? ""
        let next = webpage(raw) ? raw : ""
        let label = String((web.title ?? "").prefix(512))
        let newTitle = label.isEmpty ? (next.isEmpty ? "新标签页" : next) : label
        guard next != url || newTitle != title else { return }
        // A new document already advanced the epoch at provisional start.
        // Only a same-document URL change needs another generation here.
        if ready && next != url { epoch += 1 }
        url = next
        title = newTitle
        desktop.changed(true)
    }

    func resetFailures() {
        retry?.cancel()
        retry = nil
        crashes.removeAll()
        paused = false
    }

    func reload(force: Bool = false) {
        let nav = force ? web.reloadFromOrigin() : web.reload()
        if !begin(nav) && !load(url) { home() }
    }

    // Register a native request synchronously so that a snapshot requested
    // while loading belongs to this document, including its server redirects.
    @discardableResult
    private func begin(_ nav: WKNavigation?) -> Bool {
        guard let nav else { return false }
        if nav === navigation { return true }
        retry?.cancel()
        if previous == nil { previous = (url,title) }
        navigation = nav
        committed = false
        epoch += 1
        ready = false
        pending = true
        closeWhenIdle = false
        desktop?.changed(false)
        return true
    }

    func webView(_ view: WKWebView, didStartProvisionalNavigation nav: WKNavigation!) {
        begin(nav)
    }

    func webView(_ view: WKWebView, didCommit nav: WKNavigation!) {
        guard nav === navigation else { return }
        frames.reset()
        committed = true
        previous = nil
        metadata()
    }

    func webView(_ view: WKWebView, didFinish nav: WKNavigation!) {
        guard nav === navigation else { return }
        previous = nil
        ready = true
        pending = false
        metadata()
        desktop?.changed(true)
        releaseWaiters(true)
    }

    func webView(_ view: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        failed(navigation, error)
    }
    func webView(_ view: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        failed(navigation, error)
    }

    private func failed(_ nav: WKNavigation?, _ error: Error) {
        guard nav === navigation else { return }
        let code = (error as NSError).code
        if let previous, !committed { (url,title) = previous }
        previous = nil
        pending = false
        ready = web.url != nil && !paused
        // Converting the navigation to WKDownload interrupts the load while
        // the original document remains usable.
        if code != NSURLErrorCancelled && code != 102 {
            if !ready { title = "加载失败" }
            desktop?.notice("error","网页加载失败，请检查网络或刷新重试。")
        }
        desktop?.changed(false)
        releaseWaiters(false)
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        epoch += 1
        frames.reset()
        ready = false
        pending = false
        releaseWaiters(false)
        let now = ProcessInfo.processInfo.systemUptime
        crashes = crashes.filter { now - $0 < 60 } + [now]
        retry?.cancel()
        if crashes.count > 3 {
            paused = true
            desktop?.notice("error","网页进程多次终止，已暂停，请手动刷新。")
        } else {
            let work = DispatchWorkItem { [weak self] in self?.reload() }
            retry = work
            DispatchQueue.main.asyncAfter(deadline: .now() + Double(crashes.count), execute: work)
        }
        desktop?.changed(false)
    }

    private func allowed(_ action: WKNavigationAction) -> Bool {
        guard let target = action.request.url?.absoluteString else { return false }
        if webpage(target) || target == "about:blank" || target == "about:srcdoc" { return true }
        let source = action.sourceFrame.request.url?.absoluteString ?? ""
        // Retain WebKit's own origin and download checks for frame-owned Blobs.
        if target.hasPrefix("blob:") {
            let origin = action.sourceFrame.securityOrigin
            let port = origin.port > 0 ? ":\(origin.port)" : ""
            let address = "\(origin.protocol)://\(origin.host)\(port)"
            return [address,source,url,opener?.url ?? ""].contains { query("blob",target,$0) != nil }
        }
        return false
    }

    func webView(_ view: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void) {
        guard let desktop, !desktop.closing, allowed(action) else {
            if action.targetFrame?.isMainFrame == true {
                self.desktop?.notice("error","已阻止不支持的网页地址。")
            }
            decisionHandler(.cancel)
            return
        }
        decisionHandler(desktop.downloads.shouldDownload(action) ? .download : .allow)
    }

    func webView(_ view: WKWebView, decidePolicyFor response: WKNavigationResponse,
                 decisionHandler: @escaping @MainActor @Sendable (WKNavigationResponsePolicy) -> Void) {
        guard let desktop, !desktop.closing else { decisionHandler(.cancel); return }
        decisionHandler(desktop.downloads.shouldDownload(response) ? .download : .allow)
    }

    func webView(_ view: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        downloadStarted(download)
    }
    func webView(_ view: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        downloadStarted(download)
    }
    private func downloadStarted(_ download: WKDownload) {
        guard let desktop, !desktop.closing else { download.cancel(nil); return }
        if opener != nil && url.isEmpty { closeWhenIdle = true }
        desktop.downloads.track(download, in: web)
    }

    func webView(_ view: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        guard let desktop, !desktop.closing, allowed(navigationAction) else { return nil }
        // Returning the actual view preserves the request method, referrer,
        // cookies, opener and pending script navigation. Never replay it as GET.
        return desktop.open(configuration: configuration, opener: self)?.web
    }

    func webViewDidClose(_ view: WKWebView) {
        guard opener != nil, let desktop else { return }
        closeWhenIdle = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self, weak desktop] in
            guard let self, let desktop, self.closeWhenIdle, !desktop.downloads.busy(view) else { return }
            desktop.closeTab(self)
        }
    }

    // A site may ask for input only on its own visible tab. No application
    // commands are reachable through script dialogs or file upload requests.
    private func prompt(_ frame: WKFrameInfo, _ message: String, confirm: Bool, input: String? = nil) -> (Bool,String) {
        guard let desktop, desktop.interactive, desktop.active === self,
              desktop.window.isKeyWindow, frame.isMainFrame else { return (false,"") }
        let alert = NSAlert()
        alert.messageText = "网页提示 · " + frame.securityOrigin.host
        alert.informativeText = String(message.prefix(2048))
        alert.addButton(withTitle: "确定")
        if confirm { alert.addButton(withTitle: "取消") }
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 320, height: 24))
        if let input { field.stringValue = input; alert.accessoryView = field }
        return (alert.runModal() == .alertFirstButtonReturn, field.stringValue)
    }

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping @MainActor @Sendable () -> Void) {
        _ = prompt(frame, message, confirm: false)
        completionHandler()
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping @MainActor @Sendable (Bool) -> Void) {
        completionHandler(prompt(frame, message, confirm: true).0)
    }

    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt message: String,
                 defaultText: String?, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping @MainActor @Sendable (String?) -> Void) {
        let (ok, text) = prompt(frame, message, confirm: true, input: defaultText ?? "")
        completionHandler(ok ? text : nil)
    }

    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping @MainActor @Sendable ([URL]?) -> Void) {
        guard let desktop, desktop.interactive, desktop.active === self, desktop.window.isKeyWindow else {
            completionHandler(nil)
            return
        }
        let panel = NSOpenPanel()
        panel.message = "选择要上传至 \(frame.securityOrigin.host) 的文件"
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = parameters.allowsMultipleSelection
        panel.beginSheetModal(for: desktop.window) { result in completionHandler(result == .OK ? panel.urls : nil) }
    }
}
