import Foundation

/// Exercises the real macOS Keychain with a unique, public synthetic value.
/// Never queries, replaces, or removes Finn's real credential entry.
@main struct KeychainTests {
    static func main() throws {
        let service = "org.finnagent.test." + UUID().uuidString
        guard try FinnKeychain.load(service: service) == nil else {
            throw NSError(domain: "FinnKeychainTests", code: 1)
        }
        defer { try? FinnKeychain.delete(service: service) }
        try FinnKeychain.save("public-synthetic-value-A", service: service)
        let first = try FinnKeychain.load(service: service)
        precondition(first == "public-synthetic-value-A")
        try FinnKeychain.save("public-synthetic-value-B", service: service)
        let updated = try FinnKeychain.load(service: service)
        precondition(updated == "public-synthetic-value-B")
        try FinnKeychain.delete(service: service)
        let deleted = try FinnKeychain.load(service: service)
        precondition(deleted == nil)
        let report: [String: Any] = ["suite": "macos_keychain_roundtrip", "passed": true,
            "checks": ["missing entry", "save", "read", "update", "delete", "absence after delete"],
            "date_utc": ISO8601DateFormatter().string(from: Date()),
            "limits": "Unique synthetic service and public values; no real credential touched. Not a GUI connection or signed-app upgrade test."]
        if CommandLine.arguments.count == 2 {
            let data = try JSONSerialization.data(withJSONObject: report, options: [.prettyPrinted, .sortedKeys])
            try data.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
        }
        print("macOS Keychain: isolated synthetic save/read/update/delete roundtrip passed; no real credentials touched.")
    }
}
