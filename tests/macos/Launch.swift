// Observe the production process from outside the bundle on a disposable Mac.
// No accessibility permission, screenshots, test arguments or injected code.
import AppKit
import CoreGraphics

let pid = pid_t(CommandLine.arguments[1])!
let limit = Date(timeIntervalSinceNow: 60)
while Date() < limit {
    if let app = NSRunningApplication(processIdentifier: pid),
       app.isFinishedLaunching, app.bundleIdentifier == "com.searchagent.desktop",
       let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                                 kCGNullWindowID) as? [[String: Any]] {
        for item in windows {
            guard item[kCGWindowOwnerPID as String] as? pid_t == pid,
                  let bounds = item[kCGWindowBounds as String] as? [String: Double],
                  (bounds["Width"] ?? 0) > 740, (bounds["Height"] ?? 0) > 440 else { continue }
            print("Production window presented after both panel handshakes")
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 1))
            exit(app.terminate() ? 0 : 2)
        }
    }
    RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.2))
}
print("No main window before timeout")
exit(1)
