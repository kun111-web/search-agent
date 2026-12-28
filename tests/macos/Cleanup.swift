// Run after the QA process exits. Only the generated data store is removed.
import AppKit
import WebKit

let app = NSApplication.shared
let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true).resolvingSymlinksInPath()
guard root.lastPathComponent.hasPrefix("native-test-"),
      root.deletingLastPathComponent().path == FileManager.default.temporaryDirectory.resolvingSymlinksInPath().path,
      let id = UUID(uuidString: try String(contentsOf: root.appendingPathComponent("id"), encoding:.utf8))
else { exit(1) }
WKWebsiteDataStore.remove(forIdentifier: id) { error in
    exit(error == nil ? 0 : 1)
}
DispatchQueue.main.asyncAfter(deadline:.now() + 20) { exit(2) }
app.run()
