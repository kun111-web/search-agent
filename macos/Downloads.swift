import AppKit
import Compression
import Darwin
import WebKit

// Only the isolated world can report a trusted hit. It supplies no URL or command.
// The native menu must be selected before the originating frame consumes its hit.
@MainActor
private final class LinkHit: NSObject, WKScriptMessageHandler {
    static let world = WKContentWorld.world(name: "SearchAgent.LinkHit")
    static let source = #"""
    (() => {
      let hit;
      addEventListener('contextmenu', event => {
        if (!event.isTrusted) return;
        const link = event.composedPath().find(e =>
          e instanceof HTMLAnchorElement || e instanceof HTMLAreaElement);
        const token = crypto.getRandomValues(new Uint32Array(4)).join('-');
        hit = link?.hasAttribute('href') &&
          (/^https?:$/.test(link.protocol) ||
           (link.protocol === 'blob:' && link.origin === location.origin)) ?
          { link, token, url:link.href, page:location.href, time:performance.now() } : null;
        webkit.messageHandlers.linkHit.postMessage(hit ? token : '');
      }, true);
      globalThis.saveLink = token => {
        let link, url;
        if (token) {
          const h = hit;
          hit = null;
          if (!h || token !== h.token || performance.now() - h.time > 120000 ||
              h.page !== location.href || !h.link.isConnected || h.link.ownerDocument !== document ||
              h.link.href !== h.url) return false;
          ({link, url} = h);
        } else {
          // Only explicit PDF targets. Never infer a GET from a site's XHR/POST.
          const targets = new Map();
          for (const el of document.querySelectorAll('embed[src],object[data],iframe[src],a[href]')) {
            const raw = el.href || el.src || el.data;
            let u;
            try { u = new URL(raw, document.baseURI) } catch { continue }
            if (!/^https?:$/.test(u.protocol) &&
                !(u.protocol === 'blob:' && u.origin === location.origin)) continue;
            if (/\.pdf$/i.test(u.pathname) || el.type === 'application/pdf' ||
                (u.protocol === 'blob:' && el instanceof HTMLAnchorElement))
              targets.set(u.href, el);
          }
          if (targets.size !== 1) return false;
          [[url, link]] = [...targets];
        }
        const a = document.createElement('a');
        a.href = url;
        a.download = link.download || (token ? '' : '文档.pdf');
        a.rel = link.relList?.contains('noreferrer') ? 'noreferrer' : 'noopener';
        a.referrerPolicy = link.referrerPolicy || '';
        if (a.origin !== location.origin) a.target = '_blank';
        a.click();
        return true;
      };
    })();
    """#

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let web = message.webView as? DownloadWebView, let token = message.body as? String,
              let scheme = message.frameInfo.request.url?.scheme?.lowercased(),
              ["http", "https", "blob"].contains(scheme) else { return }
        web.hit = token.isEmpty ? nil : (message.frameInfo, token, ProcessInfo.processInfo.systemUptime)
    }
}

@MainActor
final class DownloadWebView: WKWebView {
    weak var downloads: Downloads?
    fileprivate var hit: (WKFrameInfo, String, TimeInterval)?

    override init(frame: CGRect, configuration: WKWebViewConfiguration) {
        let controller = configuration.userContentController
        // Popup configurations can share the opener's user content controller.
        if !controller.userScripts.contains(where: { $0.source == LinkHit.source }) {
            controller.add(LinkHit(), contentWorld: LinkHit.world, name: "linkHit")
            controller.addUserScript(WKUserScript(source: LinkHit.source, injectionTime: .atDocumentStart,
                                                   forMainFrameOnly: false, in: LinkHit.world))
        }
        super.init(frame: frame, configuration: configuration)
    }

    required init?(coder: NSCoder) { return nil }

    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) {
        super.willOpenMenu(menu, with: event)
        guard let (_, token, time) = hit, ProcessInfo.processInfo.systemUptime - time < 2 else { return }
        let item = NSMenuItem(title: "下载链接文件（当前登录态）", action: #selector(downloadLink(_:)), keyEquivalent: "")
        item.representedObject = token
        item.target = self
        menu.insertItem(item, at: 0)
    }

    @objc private func downloadLink(_ item: NSMenuItem) {
        guard let (frame, token, _) = hit, token == (item.representedObject as? String) else { return }
        hit = nil
        downloads?.request(self, frame: frame, token: token)
    }
}

private enum DownloadIssue: String, Error {
    case denied = "文件下载失败，请检查登录状态或访问权限。"
    case failed = "文件下载失败，请检查网络或稍后重试。"
    case write = "无法安全保存文件，请检查下载目录、权限或磁盘空间。"
    case pdf = "文件不是有效 PDF，可能已损坏或需要登录。"
    case document = "文件与文档格式不符、已加密或不受支持，请检查下载来源。"
    case cancelled = "下载已取消，未完成的文件不会保存。"
    case export = "网页导出失败，请等待页面加载完毕后再试。"
    case changed = "文件已被替换或更改，请在下载目录中确认。"
}

// Validate the ZIP directory and the actual document parts without extracting
// paths to disk. Limit inflation to the metadata and a prefix of the main XML.
private struct OfficePackage {
    let data: Data

    private func number(_ start: Int, _ bytes: Int = 2) -> Int {
        var result = 0
        for i in 0..<bytes { result |= Int(data[start + i]) << (8 * i) }
        return result
    }

    private func part(_ name: Data, _ entry: Int, limit: Int) throws -> String {
        let offset = number(entry + 42, 4)
        let size = number(entry + 20, 4)
        let plain = number(entry + 24, 4)
        let method = number(entry + 10)
        guard offset + 30 <= data.count, number(offset, 4) == 0x04034b50,
              number(offset + 8) == method, number(offset + 6) & 1 == 0,
              number(offset + 26) == name.count, size > 0, plain > 0 else { throw DownloadIssue.document }
        let start = offset + 30 + name.count + number(offset + 28)
        guard start + size <= entry, data[(offset + 30)..<(offset + 30 + name.count)] == name else {
            throw DownloadIssue.document
        }
        let length = min(limit, plain)
        if method == 0, size == plain {
            return String(decoding: data[start..<(start + length)], as: UTF8.self)
        }
        guard method == 8 else { throw DownloadIssue.document }
        var buffer = [UInt8](repeating: 0, count: length)
        let decoded = data.withUnsafeBytes { (source: UnsafeRawBufferPointer) in
            compression_decode_buffer(&buffer, length, source.bindMemory(to: UInt8.self).baseAddress! + start,
                                      size, nil, COMPRESSION_ZLIB)
        }
        guard decoded == length else { throw DownloadIssue.document }
        return String(decoding: buffer, as: UTF8.self)
    }

    func validate(_ ext: String) throws {
        let parts = [
            "docx": ("word/document.xml", "wordprocessingml.document", "document"),
            "xlsx": ("xl/workbook.xml", "spreadsheetml.sheet", "workbook"),
            "pptx": ("ppt/presentation.xml", "presentationml.presentation", "presentation")
        ]
        guard let (main, type, root) = parts[ext], data.starts(with: [80, 75, 3, 4]),
              let end = data.range(of: Data([80, 75, 5, 6]), options: .backwards,
                                   in: max(0, data.count - 65557)..<data.count)?.lowerBound,
              end + 22 <= data.count, end + 22 + number(end + 20) == data.count,
              number(end + 4, 4) == 0, number(end + 8) == number(end + 10) else {
            throw DownloadIssue.document
        }
        var pos = number(end + 16, 4)
        guard pos + number(end + 12, 4) == end else { throw DownloadIssue.document }
        var found: [String: String] = [:]
        for _ in 0..<number(end + 10) {
            guard pos + 46 <= end, number(pos, 4) == 0x02014b50 else { throw DownloadIssue.document }
            let start = pos + 46
            let stop = start + number(pos + 28)
            guard stop <= end else { throw DownloadIssue.document }
            let name = String(decoding: data[start..<stop], as: UTF8.self)
            if name.lowercased().hasSuffix("vbaproject.bin") { throw DownloadIssue.document }
            if name == main || name == "[Content_Types].xml" || name == "_rels/.rels" {
                guard found[name] == nil else { throw DownloadIssue.document }
                found[name] = try part(Data(name.utf8), pos, limit: name == main ? 8192 : 1_048_576)
            }
            pos = stop + number(pos + 30) + number(pos + 32)
        }
        guard pos == end, let xml = found[main], let types = found["[Content_Types].xml"],
              types.contains("/" + main), types.contains(type + ".main+xml"),
              found["_rels/.rels"]?.contains(main) == true,
              xml.range(of: "<([a-zA-Z0-9_]+:)?\(root)[\\s>/]", options: .regularExpression) != nil else {
            throw DownloadIssue.document
        }
    }
}

// Staging lives on the destination volume. Only the file queue touches the
// filesystem. The main actor can request cancellation even during validation.
// created and published are confined to Downloads.io. All other properties
// are immutable, except for Progress's thread-safe cancellation flag.
final class DownloadStage: @unchecked Sendable {
    static let formats = [
        "application/pdf": "pdf", "application/x-pdf": "pdf",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document": "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet": "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation": "pptx",
        "application/msword": "doc", "application/vnd.ms-excel": "xls",
        "application/vnd.ms-powerpoint": "ppt"
    ]

    let root: URL
    let folder: URL
    let stem: String
    let ext: String
    let cancellation = Progress(totalUnitCount: 1)
    private var created: stat?
    private var published: stat?

    var path: URL { folder.appendingPathComponent("content") }
    var canOpen: Bool { Self.formats.values.contains(ext) }

    init(directory: URL, suggested: String, mime: String = "", origin: URL? = nil) {
        root = directory
        folder = directory.appendingPathComponent(".sa-" + UUID().uuidString, isDirectory: true)
        let leaf = suggested.replacingOccurrences(of: "\\", with: "/").components(separatedBy: "/").last ?? ""
        let forbidden = CharacterSet.controlCharacters.union(CharacterSet(charactersIn: "<>:\"|?*\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}"))
        let clean = leaf.components(separatedBy: forbidden).joined(separator: "_")
            .trimmingCharacters(in: CharacterSet(charactersIn: ". "))
        let suffix = (clean as NSString).pathExtension.lowercased()
        let original = origin?.pathExtension.lowercased() ?? ""
        let expected = Self.formats[mime.lowercased()] ?? (Self.formats.values.contains(original) ? original : nil)
        // A suggested extension never grants permission to launch an arbitrary app.
        let saveOnly = ["csv", "txt", "rtf", "odt", "ods", "odp", "zip", "jpg", "jpeg", "png", "gif", "webp",
                        "mp3", "mp4", "mov", "json", "md", "xml", "tar", "gz", "7z", "rar"]
        ext = expected ?? (Self.formats.values.contains(suffix) || saveOnly.contains(suffix) ? suffix : "bin")
        var base = (clean as NSString).deletingPathExtension
        if base.utf8.count > 180 {
            base = String(base.unicodeScalars.prefix(45))
        }
        stem = base.isEmpty ? "下载文件" : base
    }

    static func ensureRoot(_ root: URL) throws {
        guard root.isFileURL, root.path.hasPrefix("/") else { throw DownloadIssue.write }
        let parent = root.deletingLastPathComponent()
        guard directoryExists(parent) else { throw DownloadIssue.write }
        let permissions: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true, attributes: permissions)
        guard directoryExists(root) else { throw DownloadIssue.write }
    }

    private static func directoryExists(_ url: URL) -> Bool {
        var status = stat()
        return lstat(url.path, &status) == 0 && status.st_mode & S_IFMT == S_IFDIR
    }

    func prepare() throws {
        guard !cancellation.isCancelled else { throw DownloadIssue.cancelled }
        try Self.ensureRoot(root)
        var info = stat()
        guard mkdir(folder.path, 0o700) == 0, lstat(folder.path, &info) == 0,
              info.st_mode & S_IFMT == S_IFDIR else { throw DownloadIssue.write }
        created = info
    }

    private func ownsFolder() -> Bool {
        var current = stat()
        guard let created, Self.directoryExists(root), lstat(folder.path, &current) == 0 else { return false }
        return current.st_mode & S_IFMT == S_IFDIR && created.st_dev == current.st_dev &&
            created.st_ino == current.st_ino
    }

    func discard() {
        guard ownsFolder() else { return }
        created = nil
        try? FileManager.default.removeItem(at: folder)
    }

    private func validate(_ url: URL) throws -> stat {
        var info = stat()
        guard Self.directoryExists(root), lstat(url.path, &info) == 0,
              info.st_mode & S_IFMT == S_IFREG, info.st_nlink == 1, info.st_size > 0 else {
            throw DownloadIssue.write
        }
        guard canOpen else { return info }
        let data = try Data(contentsOf: url, options: .mappedIfSafe)
        switch ext {
        case "pdf":
            guard data.starts(with: "%PDF-".utf8),
                  data.suffix(2048).range(of: Data("%%EOF".utf8)) != nil,
                  let provider = CGDataProvider(data: data as CFData),
                  let pdf = CGPDFDocument(provider), pdf.numberOfPages > 0, pdf.page(at: 1) != nil else {
                throw DownloadIssue.pdf
            }
        case "docx", "xlsx", "pptx":
            try OfficePackage(data: data).validate(ext)
        default:
            // Compound binary Office files have a directory of UTF-16 stream
            // names. A generic OLE signature alone is insufficient.
            let streams = ["doc": ["WordDocument"], "xls": ["Workbook", "Book"], "ppt": ["PowerPoint Document"]]
            guard data.count >= 1024, data.starts(with: [208,207,17,224,161,177,26,225]),
                  data[28] == 254, data[29] == 255, [9, 12].contains(data[30]), data[31] == 0,
                  let names = streams[ext] else { throw DownloadIssue.document }
            let sector = 1 << Int(data[30])
            let first = data[48..<52].reversed().reduce(0) { ($0 << 8) + Int($1) }
            let start = (first + 1) * sector
            guard start + sector <= data.count, data[start + 66] == 5 else { throw DownloadIssue.document }
            let matches = stride(from: start + 128, through: data.count - 128, by: 128).contains { offset in
                guard data[offset + 66] == 2 else { return false }
                return names.contains { name in
                    let bytes = (name + "\0").data(using: .utf16LittleEndian)!
                    return Int(data[offset + 64]) == bytes.count && data[offset..<(offset + bytes.count)] == bytes
                }
            }
            if !matches { throw DownloadIssue.document }
        }
        return info
    }

    func publish(pdf: Data? = nil) throws -> URL {
        guard ownsFolder() else { throw DownloadIssue.write }
        defer { discard() }
        guard !cancellation.isCancelled else { throw DownloadIssue.cancelled }
        if let pdf { try pdf.write(to: path, options: .withoutOverwriting) }
        let info = try validate(path)
        guard ownsFolder(), lchmod(path.path, 0o600) == 0 else { throw DownloadIssue.write }
        for n in 0..<10000 {
            guard !cancellation.isCancelled else { throw DownloadIssue.cancelled }
            let name = stem + (n == 0 ? "" : " (\(n))") + "." + ext
            let target = root.appendingPathComponent(name)
            // Exclusive rename retains the original inode and quarantine attributes.
            if renamex_np(path.path, target.path, UInt32(RENAME_EXCL)) == 0 {
                published = info
                return target
            }
            if errno != EEXIST { break }
        }
        throw DownloadIssue.write
    }

    func checkForOpening(_ file: URL) throws {
        guard let published, canOpen, file.pathExtension == ext else { throw DownloadIssue.changed }
        let current = try validate(file)
        guard current.st_dev == published.st_dev, current.st_ino == published.st_ino,
              current.st_size == published.st_size,
              current.st_mtimespec.tv_sec == published.st_mtimespec.tv_sec,
              current.st_mtimespec.tv_nsec == published.st_mtimespec.tv_nsec else { throw DownloadIssue.changed }
    }
}

@MainActor
final class Downloads: NSObject, WKDownloadDelegate {
    var notice: (String, String) -> Void = { _, _ in }
    var settled: (WKWebView) -> Void = { _ in }
    private let directory: URL
    private let interactive: Bool
    private let io = DispatchQueue(label: "SearchAgent.downloads", qos: .utility)
    private var closed = false

    @MainActor private final class Job {
        weak var web: WKWebView?
        var transfer: WKDownload?
        var stage: DownloadStage?
        var timeout: DispatchWorkItem?
        init(_ web: WKWebView, _ transfer: WKDownload?) {
            self.web = web
            self.transfer = transfer
        }
    }
    private var jobs: [Job] = []
    var idle: Bool { jobs.isEmpty }

    init(directory: URL? = nil, interactive: Bool = true) {
        if let directory {
            self.directory = directory
        } else {
            let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
                ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Downloads")
            self.directory = downloads.appendingPathComponent("Search Agent", isDirectory: true)
        }
        self.interactive = interactive
        super.init()
    }

    private func allowed(_ url: URL?) -> Bool {
        guard let scheme = url?.scheme?.lowercased() else { return false }
        return ["https", "http", "blob"].contains(scheme)
    }

    func shouldDownload(_ action: WKNavigationAction) -> Bool {
        action.shouldPerformDownload && allowed(action.request.url)
    }

    func shouldDownload(_ navigation: WKNavigationResponse) -> Bool {
        let response = navigation.response
        guard allowed(response.url) else { return false }
        var attachment = false
        if let http = response as? HTTPURLResponse {
            attachment = http.value(forHTTPHeaderField: "Content-Disposition")?
                .components(separatedBy: ";").first?.trimmingCharacters(in: .whitespaces).lowercased() == "attachment"
            if !(200...299).contains(http.statusCode) {
                if attachment || [401, 403].contains(http.statusCode) || response.url?.pathExtension.lowercased() == "pdf" {
                    notice("error", DownloadIssue.denied.rawValue)
                }
                return false
            }
        }
        return attachment || !navigation.canShowMIMEType ||
            DownloadStage.formats[response.mimeType?.lowercased() ?? ""] != nil
    }

    func busy(_ web: WKWebView) -> Bool { jobs.contains { $0.web === web } }

    private func start(_ web: WKWebView, _ transfer: WKDownload?) -> Job {
        let job = Job(web, transfer)
        jobs.append(job)
        let timeout = DispatchWorkItem { [weak self, weak job] in
            if let job { self?.stop(job, error: .failed) }
        }
        job.timeout = timeout
        DispatchQueue.main.asyncAfter(deadline: .now() + (transfer == nil ? 60 : 1800), execute: timeout)
        notice("progress", transfer == nil ? "正在将当前网页保存为 PDF…" : "正在下载文件…")
        return job
    }

    func track(_ download: WKDownload, in web: WKWebView) {
        guard !closed else { download.cancel(nil); return }
        download.delegate = self
        _ = start(web, download)
    }

    func download(_ download: WKDownload, willPerformHTTPRedirection response: HTTPURLResponse,
                  newRequest request: URLRequest, decisionHandler: @escaping @MainActor @Sendable (WKDownload.RedirectPolicy) -> Void) {
        let scheme = request.url?.scheme?.lowercased()
        decisionHandler(!closed && (scheme == "http" || scheme == "https") ? .allow : .cancel)
    }

    func download(_ download: WKDownload, decideDestinationUsing response: URLResponse,
                  suggestedFilename: String, completionHandler: @escaping @MainActor @Sendable (URL?) -> Void) {
        guard let job = jobs.first(where: { $0.transfer === download }) else {
            completionHandler(nil)
            return
        }
        let status = (response as? HTTPURLResponse)?.statusCode ?? 200
        let mime = response.mimeType?.lowercased() ?? ""
        guard allowed(response.url), (200...299).contains(status), status != 206,
              mime != "text/html", mime != "application/xhtml+xml" else {
            job.transfer = nil
            completionHandler(nil)
            stop(job, error: .denied)
            return
        }
        let stage = DownloadStage(directory: directory, suggested: suggestedFilename, mime: mime, origin: response.url)
        job.stage = stage
        io.async { [weak self, weak job] in
            let ready = (try? stage.prepare()) != nil
            DispatchQueue.main.async { [weak self, weak job] in
                guard let self, let job, !stage.cancellation.isCancelled else {
                    completionHandler(nil)
                    return
                }
                if !ready { job.transfer = nil }
                completionHandler(ready ? stage.path : nil)
                if !ready { self.stop(job, error: .write) }
            }
        }
    }

    func downloadDidFinish(_ download: WKDownload) {
        guard let job = jobs.first(where: { $0.transfer === download }) else { return }
        job.transfer = nil
        publish(job)
    }

    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        guard let job = jobs.first(where: { $0.transfer === download }) else { return }
        job.transfer = nil
        stop(job, error: .failed)
    }

    func exportPDF(_ web: WKWebView) {
        guard !closed, allowed(web.url) else { notice("error", "请先打开网页。"); return }
        let job = start(web, nil)
        let page = web.url
        let title = web.title ?? ""
        job.stage = DownloadStage(directory: directory, suggested: (title.contains("://") ? "网页" : title) + ".pdf",
                                  mime: "application/pdf")
        web.createPDF(configuration: WKPDFConfiguration()) { [weak self, weak job] result in
            guard let self, let job else { return }
            guard job.web?.url == page, case .success(let pdf) = result else {
                self.stop(job, error: .export)
                return
            }
            self.publish(job, pdf: pdf)
        }
    }

    private func publish(_ job: Job, pdf: Data? = nil) {
        guard let stage = job.stage else { stop(job, error: .write); return }
        io.async { [weak self, weak job] in
            let result = Result {
                if pdf != nil { try stage.prepare() }
                return try stage.publish(pdf: pdf)
            }
            DispatchQueue.main.async { [weak self, weak job] in
                guard let self, let job, self.remove(job) else { return }
                switch result {
                case .failure(let error):
                    self.notice("error", ((error as? DownloadIssue) ?? .write).rawValue)
                case .success(let file):
                    self.notice("completed", "文件已保存：\(file.lastPathComponent)")
                    if stage.canOpen { self.confirm(file, stage: stage, web: job.web) }
                }
                self.notifyIfIdle(job)
            }
        }
    }

    private func remove(_ job: Job) -> Bool {
        guard let index = jobs.firstIndex(where: { $0 === job }) else { return false }
        jobs.remove(at: index)
        job.timeout?.cancel()
        return true
    }

    private func notifyIfIdle(_ job: Job) {
        if let web = job.web, !busy(web), !closed { settled(web) }
    }

    private func stop(_ job: Job, error: DownloadIssue) {
        guard remove(job) else { return }
        job.stage?.cancellation.cancel()
        job.transfer?.cancel(nil)
        if let stage = job.stage { io.async { stage.discard() } }
        guard !closed else { return }
        notice("error", error.rawValue)
        if error != .cancelled { notifyIfIdle(job) }
    }

    func cancel(_ web: WKWebView) {
        for job in jobs where job.web === web { stop(job, error: .cancelled) }
    }

    func shutdown() {
        closed = true
        for job in jobs { stop(job, error: .cancelled) }
        io.sync {} // Drain outstanding file writes and cancellation cleanup before termination.
    }

    private func confirm(_ file: URL, stage: DownloadStage, web: WKWebView?) {
        guard interactive, NSApp.isActive, let window = web?.window, window.isKeyWindow,
              window.attachedSheet == nil else { return }
        let prompt = NSAlert()
        prompt.messageText = "文件已下载"
        prompt.informativeText = "\(file.lastPathComponent)\n请仅在信任来源时打开。"
        prompt.addButton(withTitle: "完成")
        prompt.addButton(withTitle: "在访达中显示")
        prompt.addButton(withTitle: "使用默认应用打开")
        prompt.beginSheetModal(for: window) { [weak self] choice in
            guard let self, !self.closed else { return }
            if choice == .alertSecondButtonReturn {
                NSWorkspace.shared.activateFileViewerSelecting([file])
            } else if choice == .alertThirdButtonReturn {
                self.io.async { [weak self] in
                    let checked = (try? stage.checkForOpening(file)) != nil
                    DispatchQueue.main.async { [weak self] in
                        guard let self, !self.closed else { return }
                        if !checked { self.notice("error", DownloadIssue.changed.rawValue) }
                        else if !NSWorkspace.shared.open(file) { self.notice("error", "打开失败，请查看下载文件夹。") }
                    }
                }
            }
        }
    }

    func openFolder() {
        guard interactive, !closed else { return }
        let root = directory
        io.async { [weak self] in
            let ready = (try? DownloadStage.ensureRoot(root)) != nil
            DispatchQueue.main.async { [weak self] in
                guard let self, !self.closed else { return }
                if !ready || !NSWorkspace.shared.open(root) { self.notice("error", "无法打开下载文件夹。") }
            }
        }
    }

    func request(_ web: WKWebView, frame: WKFrameInfo? = nil, token: String = "") {
        guard !closed else { return }
        web.callAsyncJavaScript("return globalThis.saveLink?.(token) ?? false", arguments: ["token": token],
                                in: frame, in: LinkHit.world) { [weak self] result in
            if ((try? result.get()) as? Bool) != true {
                self?.notice("error", token.isEmpty ? "未识别到唯一的 PDF，请右键下载链接或使用网站下载按钮。" :
                            "附件链接已失效，请重新右键下载。")
            }
        }
    }

    func menu(_ web: WKWebView?) {
        guard interactive, !closed else { return }
        let menu = NSMenu()
        menu.autoenablesItems = false
        for (index, title) in ["下载页面中的 PDF", "将当前网页保存为 PDF", "打开下载文件夹"].enumerated() {
            let item = menu.addItem(withTitle: title, action: #selector(fileAction(_:)), keyEquivalent: "")
            item.tag = index
            item.target = self
            item.representedObject = web
            item.isEnabled = index == 2 || allowed(web?.url)
        }
        menu.popUp(positioning: nil, at: NSEvent.mouseLocation, in: nil)
    }

    @objc private func fileAction(_ sender: NSMenuItem) {
        if sender.tag == 2 { openFolder(); return }
        guard let web = sender.representedObject as? WKWebView else { return }
        if sender.tag == 0 { request(web) } else { exportPDF(web) }
    }
}
