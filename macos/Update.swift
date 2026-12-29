import Darwin
import Foundation

// Rust has authenticated the disk image and holds its private directory until
// the core stops. Only a validated sibling bundle can replace the running app.
final class AppUpdate {
    let app: URL
    private let staging: URL
    private var candidate: URL { staging.appendingPathComponent("Search Agent.app") }
    private var preserve = false

    private init(app: URL) throws {
        self.app = app
        staging = app.deletingLastPathComponent().appendingPathComponent(".search-agent-" + UUID().uuidString)
        try FileManager.default.createDirectory(at:staging, withIntermediateDirectories:false,
                                                attributes:[.posixPermissions:0o700])
    }

    deinit {
        if !preserve { try? FileManager.default.removeItem(at:staging) }
    }

    enum Failure: Error { case invalid }
    private static func run(_ binary: String, _ args: [String]) throws {
        let task = Process()
        task.executableURL = URL(fileURLWithPath:binary)
        task.arguments = args
        task.standardInput = FileHandle.nullDevice
        task.standardOutput = FileHandle.nullDevice
        task.standardError = FileHandle.nullDevice
        try task.run()
        task.waitUntilExit()
        guard task.terminationStatus == 0 else { throw Failure.invalid }
    }

    static func prepare(image: URL, version: String, app: URL) throws -> AppUpdate {
        let fm = FileManager.default
        guard app.pathExtension == "app", !app.path.hasPrefix("/Volumes/"),
              try app.resourceValues(forKeys:[.isSymbolicLinkKey]).isSymbolicLink == false,
              fm.isWritableFile(atPath:app.deletingLastPathComponent().path) else { throw Failure.invalid }
        let update = try AppUpdate(app:app)
        let mount = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at:mount,withIntermediateDirectories:false,attributes:[.posixPermissions:0o700])
        defer { _ = rmdir(mount.path) }
        try run("/usr/bin/hdiutil",["attach","-readonly","-nobrowse","-noautoopen","-quiet","-mountpoint",mount.path,image.path])
        defer { try? run("/usr/bin/hdiutil",["detach","-quiet",mount.path]) }
        let source = mount.appendingPathComponent("Search Agent.app")
        try run("/usr/bin/ditto",[source.path,update.candidate.path])
        let plist = try Data(contentsOf:update.candidate.appendingPathComponent("Contents/Info.plist"))
        guard let info = try PropertyListSerialization.propertyList(from:plist,format:nil) as? [String:Any],
              info["CFBundleIdentifier"] as? String == "com.searchagent.desktop",
              info["CFBundleExecutable"] as? String == "SearchAgent",
              info["SearchAgentVersion"] as? String == version else { throw Failure.invalid }
        try run("/usr/bin/codesign",["--verify","--deep","--strict",update.candidate.path])
        return update
    }

    func swap() -> Bool {
        guard renamex_np(app.path,candidate.path,UInt32(RENAME_SWAP)) == 0 else { return false }
        preserve.toggle()
        return true
    }

    func launched() {
        preserve = false
        try? FileManager.default.removeItem(at:staging)
    }
}
