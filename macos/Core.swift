import AppKit

typealias Object = [String: Any]

func query(_ command: String, _ value: String = "", _ other: String = "") -> String? {
    guard !value.utf8.contains(0), !other.utf8.contains(0),
          let text = sa_query(command, value, other) else { return nil }
    defer { sa_free(text) }
    return String(validatingUTF8: text)
}

func webpage(_ url: String) -> Bool {
    query("valid", url) != nil
}

// Swift hands off owned data before returning to Rust. WebKit and AppKit
// objects live on the main actor and never cross the native ABI.
private func receiveNative(_ text: UnsafePointer<CChar>?) {
    guard let text else { return }
    autoreleasepool {
        let data = Data(bytes: text, count: strlen(text))
        guard let event = try? JSONSerialization.jsonObject(with: data) as? Object else { return }
        DispatchQueue.main.async { Desktop.current?.receive(event) }
    }
}

@MainActor
final class Core {
    // Only the serial bridge queue touches this object once started. The last
    // operation on that queue joins the storage worker after the final persist.
    private final class Handle: @unchecked Sendable {
        let ptr: UnsafeMutableRawPointer
        init(_ ptr: UnsafeMutableRawPointer) { self.ptr = ptr }
    }

    private var handle: Handle?
    private let queue = DispatchQueue(label: "com.searchagent.desktop.bridge", qos: .userInitiated)
    private var serial = 0
    private var pending = [Int: (Object) -> Void]()

    func start(_ support: URL) -> Bool {
        guard handle == nil, let ptr = sa_start(support.path, receiveNative) else { return false }
        handle = Handle(ptr)
        return true
    }

    func post(_ job: Object) {
        guard let handle else { return }
        queue.async { [weak self] in
            autoreleasepool { [weak self] in
                if JSONSerialization.isValidJSONObject(job),
                   let data = try? JSONSerialization.data(withJSONObject: job),
                   let json = String(data: data, encoding: .utf8), sa_post(handle.ptr, json) { return }
                DispatchQueue.main.async { [weak self] in
                    let error = "无法传递请求，请检查内容大小和后台服务状态。"
                    if job["op"] as? String != "reply", let token = job["token"] as? Int {
                        self?.complete(["token":token, "error":error])
                    } else {
                        Desktop.current?.notice("error", error)
                    }
                }
            }
        }
    }

    func invoke(_ channel: String, args: [Any] = [], path: URL? = nil, done: @escaping (Object) -> Void) {
        guard handle != nil, pending.count < 256 else { done(["error":"后台繁忙或已关闭"]); return }
        serial += 1
        var job: Object = ["op":"invoke", "channel":channel, "args":args, "token":serial]
        if let path { job["path"] = path.path }
        pending[serial] = done
        post(job)
    }

    func complete(_ event: Object) {
        if let token = event["token"] as? Int {
            pending.removeValue(forKey: token)?(event)
        }
    }

    func stop(_ done: @escaping @MainActor @Sendable (Bool) -> Void) {
        // terminateLater runs an AppKit modal loop. A quit requested by a
        // main-queue callback (including restore) cannot re-enter that queue.
        // Reply from a run-loop source even when startup made no handle.
        let finish: @Sendable (Bool) -> Void = { saved in
            RunLoop.main.perform(inModes: [.default, .modalPanel]) {
                MainActor.assumeIsolated { done(saved) }
            }
            CFRunLoopWakeUp(CFRunLoopGetMain())
        }
        guard let handle else { finish(false); return }
        self.handle = nil
        pending.removeAll()
        queue.async {
            finish(sa_stop(handle.ptr))
        }
    }
}
