import Foundation

@main
struct UpdateTests {
    static func main() throws {
        let app = URL(fileURLWithPath:CommandLine.arguments[1])
        let image = URL(fileURLWithPath:CommandLine.arguments[2])
        let version = CommandLine.arguments[3]
        let fm = FileManager.default
        let marker = app.appendingPathComponent("previous")
        try Data("old".utf8).write(to:marker)
        defer { try? fm.removeItem(at:marker) }
        let invalid = try? AppUpdate.prepare(image:image,version:"invalid",app:app)
        precondition(invalid == nil && fm.fileExists(atPath:marker.path))
        let update = try AppUpdate.prepare(image:image,version:version,app:app)
        precondition(update.swap() && !fm.fileExists(atPath:marker.path))
        precondition(update.swap() && fm.fileExists(atPath:marker.path))
        print("PASS verified DMG staging, wrong version refusal, atomic replacement and rollback")
    }
}
