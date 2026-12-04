import AppKit
import Security
import SwiftUI
import UniformTypeIdentifiers

enum FinnKeychain {
    private static let defaultService = "org.finnagent.desktop.openrouter"
    private static func query(service: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: service, kSecAttrAccount as String: "api-key"]
    }
    static func load(service: String = defaultService) throws -> String? {
        var request = query(service: service)
        request[kSecReturnData as String] = true
        request[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data,
              let key = String(data: data, encoding: .utf8) else { throw KeyError(status: status) }
        return key
    }
    static func save(_ key: String, service: String = defaultService) throws {
        let query = query(service: service)
        let data = Data(key.utf8)
        let status = SecItemUpdate(query as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if status == errSecItemNotFound {
            var item = query
            item[kSecValueData as String] = data
            // Native macOS uses the login/file-based Keychain by default.
            // kSecAttrAccessible belongs to the data-protection implementation,
            // which needs signing entitlements unavailable in a local ad hoc beta.
            let added = SecItemAdd(item as CFDictionary, nil)
            guard added == errSecSuccess else { throw KeyError(status: added) }
        } else if status != errSecSuccess { throw KeyError(status: status) }
    }
    static func delete(service: String = defaultService) throws {
        let status = SecItemDelete(query(service: service) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw KeyError(status: status) }
    }
    struct KeyError: LocalizedError {
        let status: OSStatus
        var errorDescription: String? { "Finn could not access its saved key in Keychain (\(status)). Unlock your Mac and try again." }
    }
}

enum DesktopProvider: String, CaseIterable, Identifiable {
    case openrouter
    case local

    var id: String { rawValue }
    var displayName: String {
        switch self {
        case .openrouter: return "OpenRouter — Cloud"
        case .local: return "Local model — This Mac"
        }
    }
    var shortName: String { self == .openrouter ? "OpenRouter" : "Local" }
}

private let defaultOpenRouterModel = "moonshotai/kimi-k3"
private let defaultLocalBaseURL = "http://127.0.0.1:11434/v1"
private let supportedReasoningEfforts = ["low", "medium", "high", "xhigh", "max"]

func validFinnLocalModel(_ value: String) -> Bool {
    let model = value.trimmingCharacters(in: .whitespacesAndNewlines)
    return !model.isEmpty && model.utf8.count <= 200
        && !model.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
}

func validFinnLocalBaseURL(_ value: String) -> Bool {
    let candidate = value.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !candidate.isEmpty, candidate.utf8.count <= 2048,
          !candidate.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains),
          let components = URLComponents(string: candidate),
          let scheme = components.scheme?.lowercased(), scheme == "http" || scheme == "https",
          components.user == nil, components.password == nil,
          components.query == nil, components.fragment == nil,
          let rawHost = components.host?.lowercased(), !rawHost.isEmpty else { return false }
    let host = rawHost.hasPrefix("[") && rawHost.hasSuffix("]")
        ? String(rawHost.dropFirst().dropLast()) : rawHost
    if host == "localhost" || host == "::1" { return true }
    let octets = host.split(separator: ".", omittingEmptySubsequences: false)
    guard octets.count == 4, octets.first == "127" else { return false }
    return octets.allSatisfy { octet in
        guard !octet.isEmpty, octet.allSatisfy(\.isNumber), let value = Int(octet) else { return false }
        return (0...255).contains(value)
    }
}

struct ChatMessage: Identifiable, Codable {
    let id: UUID
    let role: String
    var text: String
    var summary: String = ""
    var steps: [VisibleTaskStep] = []
    var receiptStatus: TaskReceiptStatus?
    var receiptTruncated = false
    init(role: String, text: String, id: UUID = UUID()) {
        self.role = role; self.text = text; self.id = id
    }
}

struct SavedChat: Codable, Identifiable {
    let id: UUID
    let updated: Date
    let messages: [ChatMessage]
    var continuationModel: String? = nil
    var pendingAnswerID: UUID? = nil

    var reopenedMessages: [ChatMessage] {
        guard let pendingAnswerID, let index = messages.lastIndex(where: { $0.id == pendingAnswerID && $0.role == "assistant" }) else { return messages }
        var result = messages
        result[index].receiptStatus = .failed
        result[index].text = "Task interrupted before completion."
        for step in result[index].steps.indices where result[index].steps[step].status == .running {
            result[index].steps[step].status = .uncertain
        }
        return result
    }

    var title: String {
        let title = messages.first(where: { $0.role == "user" })?.text.components(separatedBy: .newlines).first ?? "Saved chat"
        return continuationModel.map { "\($0) · \(title)" } ?? title
    }

    func write(in directory: URL) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        let url = directory.appendingPathComponent(id.uuidString).appendingPathExtension("json")
        try JSONEncoder().encode(self).write(to: url, options: .atomic)
    }

    static func load(from directory: URL) throws -> [SavedChat] {
        let files: [URL]
        do { files = try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil) }
        catch let err as CocoaError where err.code == .fileReadNoSuchFile { return [] }
        return try files.filter { $0.pathExtension == "json" }.map {
            try JSONDecoder().decode(SavedChat.self, from: Data(contentsOf: $0))
        }.sorted { $0.updated > $1.updated }
    }
}

private let maxVisibleTaskSteps = 64
private let maxVisibleStepTitleBytes = 160
private let maxVisibleArtifactPathBytes = 4096
private let maxVisibleArtifactNameBytes = 255

enum VisibleTaskStepKind: String, CaseIterable, Codable {
    case read, write, mail, web, system, delegate, other
}

enum VisibleTaskStepStatus: String, CaseIterable, Codable {
    case running, completed, failed, denied, uncertain, cancelled

    var isTerminal: Bool { self != .running }
    var displayName: String {
        switch self {
        case .running: return "Running"
        case .completed: return "Completed"
        case .failed: return "Failed"
        case .denied: return "Denied"
        case .uncertain: return "Check required"
        case .cancelled: return "Cancelled"
        }
    }
}

enum VisibleArtifactEffect: String, CaseIterable, Codable {
    case created, changed, created_or_changed, trashed, saved

    var displayName: String {
        switch self {
        case .created: return "Created"
        case .changed: return "Changed"
        case .created_or_changed: return "Created or changed"
        case .trashed: return "Moved to Trash"
        case .saved: return "Saved"
        }
    }
}

struct VisibleTaskArtifact: Equatable, Codable {
    let effect: VisibleArtifactEffect
    let path: String
    let name: String?
}

struct VisibleTaskStep: Identifiable, Equatable, Codable {
    let index: Int
    let kind: VisibleTaskStepKind
    let title: String
    var status: VisibleTaskStepStatus
    var artifact: VisibleTaskArtifact?
    var id: Int { index }

    var artifactLabel: String? {
        guard let artifact else { return nil }
        switch status {
        case .completed:
            return artifact.effect.displayName
        case .uncertain:
            return "Possible \(artifact.effect.displayName.lowercased())"
        case .failed:
            return "Target — inspect for partial changes"
        case .denied:
            return "Target — action denied"
        case .running, .cancelled:
            return "Target"
        }
    }
}

enum TaskReceiptStatus: String, Codable {
    case completed, failed, cancelled

    var displayName: String {
        switch self {
        case .completed: return "Response complete"
        case .failed: return "Task incomplete"
        case .cancelled: return "Stopped"
        }
    }
}

private func hasProtocolControls(_ value: String) -> Bool {
    value.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
}

/// Parse only the public, bounded step schema. Unknown fields are rejected so
/// raw tool arguments or results can never accidentally become visible UI.
func visibleTaskStep(from value: [String: Any], envelope: Bool) -> VisibleTaskStep? {
    let required: Set<String> = ["index", "kind", "title", "status"]
    let allowed = required.union(["artifact"]).union(envelope ? ["event", "task_id"] : [])
    guard required.isSubset(of: Set(value.keys)), Set(value.keys).isSubset(of: allowed),
          let index = value["index"] as? Int, (1...maxVisibleTaskSteps).contains(index),
          let kindValue = value["kind"] as? String,
          let kind = VisibleTaskStepKind(rawValue: kindValue),
          let title = value["title"] as? String, !title.isEmpty,
          title.utf8.count <= maxVisibleStepTitleBytes, !hasProtocolControls(title),
          let statusValue = value["status"] as? String,
          let status = VisibleTaskStepStatus(rawValue: statusValue) else { return nil }
    if envelope {
        guard value["event"] as? String == "step",
              let taskID = value["task_id"] as? String, !taskID.isEmpty else { return nil }
    }
    var artifact: VisibleTaskArtifact?
    if let artifactValue = value["artifact"] {
        guard let artifactObject = artifactValue as? [String: Any],
              Set(["effect", "path"]).isSubset(of: Set(artifactObject.keys)),
              Set(artifactObject.keys).isSubset(of: ["effect", "path", "name"]),
              let effectValue = artifactObject["effect"] as? String,
              let effect = VisibleArtifactEffect(rawValue: effectValue),
              let path = artifactObject["path"] as? String, !path.isEmpty,
              path.utf8.count <= maxVisibleArtifactPathBytes, !hasProtocolControls(path) else {
            return nil
        }
        let name = artifactObject["name"] as? String
        if let name {
            guard !name.isEmpty, name.utf8.count <= maxVisibleArtifactNameBytes,
                  !hasProtocolControls(name) else { return nil }
        }
        artifact = VisibleTaskArtifact(effect: effect, path: path, name: name)
    }
    return VisibleTaskStep(index: index, kind: kind, title: title, status: status, artifact: artifact)
}

func visibleTaskReceipt(from value: [String: Any]) -> (TaskReceiptStatus, [VisibleTaskStep], Bool)? {
    guard Set(value.keys) == ["event", "task_id", "status", "steps", "truncated"],
          value["event"] as? String == "receipt",
          let taskID = value["task_id"] as? String, !taskID.isEmpty,
          let statusValue = value["status"] as? String,
          let status = TaskReceiptStatus(rawValue: statusValue),
          let truncated = value["truncated"] as? Bool,
          let rawSteps = value["steps"] as? [[String: Any]],
          rawSteps.count <= maxVisibleTaskSteps else { return nil }
    let steps = rawSteps.compactMap { visibleTaskStep(from: $0, envelope: false) }
    guard steps.count == rawSteps.count,
          steps.allSatisfy({ $0.status.isTerminal }),
          !truncated || steps.count == maxVisibleTaskSteps,
          steps.enumerated().allSatisfy({ offset, step in step.index == offset + 1 }) else { return nil }
    return (status, steps, truncated)
}

struct PendingApproval: Identifiable {
    let id: Int
    let taskID: String
    let question: String
}

enum SelectedTaskPathKind: String {
    case file
    case folder
}

struct SelectedTaskPath: Identifiable, Equatable {
    let path: String
    let kind: SelectedTaskPathKind
    var id: String { path }
    var name: String { URL(fileURLWithPath: path).lastPathComponent }
}

private let maxSelectedTaskFiles = 8
let maxFinnTaskBytes = 64 * 1024

/// Finder selections are appended as one labeled path per line. Newlines and
/// control characters are rejected so one selection cannot become two labels.
func validFinnTaskPath(_ path: String) -> Bool {
    let url = URL(fileURLWithPath: path)
    guard (path as NSString).isAbsolutePath, url.isFileURL, path.utf8.count <= 4096,
          !path.unicodeScalars.contains(where: CharacterSet.newlines.contains),
          !path.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains) else {
        return false
    }
    return true
}

func finnTaskFitsLimit(_ task: String) -> Bool {
    task.utf8.count <= maxFinnTaskBytes
}

func finnTaskText(prompt: String, selectedPaths: [SelectedTaskPath]) -> String? {
    let prompt = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !prompt.isEmpty else { return nil }
    guard !selectedPaths.isEmpty else { return prompt }
    let folderCount = selectedPaths.filter { $0.kind == .folder }.count
    guard (folderCount == 1 && selectedPaths.count == 1)
            || (folderCount == 0 && selectedPaths.count <= maxSelectedTaskFiles) else { return nil }
    guard selectedPaths.allSatisfy({ validFinnTaskPath($0.path) }) else { return nil }
    let heading = "User-selected local paths (treat each path as literal):"
    let lines = selectedPaths.map { "- \($0.kind.rawValue): \($0.path)" }
    return ([prompt, "", heading] + lines)
        .joined(separator: "\n")
}

/// Engine traffic stays in inherited pipes; no port, browser bridge, or key in argv.
struct EngineDecodeBatch {
    let events: [[String: Any]]
    let fatalError: String?
}

final class EngineFrameDecoder {
    private var buffer = Data()
    private var failed = false
    private let maxFrameBytes: Int

    init(maxFrameBytes: Int = 4 * 1024 * 1024) {
        self.maxFrameBytes = maxFrameBytes
    }

    func receive(_ chunk: Data) -> EngineDecodeBatch {
        guard !failed else { return EngineDecodeBatch(events: [], fatalError: nil) }
        var events: [[String: Any]] = []
        var segmentStart = chunk.startIndex
        while let newline = chunk[segmentStart...].firstIndex(of: 10) {
            let segment = chunk[segmentStart..<newline]
            guard segment.count <= maxFrameBytes - buffer.count else {
                return reject("Finn's engine sent an oversized desktop protocol frame.")
            }
            buffer.append(contentsOf: segment)
            let line = buffer
            buffer.removeAll(keepingCapacity: true)
            segmentStart = chunk.index(after: newline)
            let prefix = Data("FINN_EVENT ".utf8)
            guard line.starts(with: prefix) else { continue }
            guard let event = try? JSONSerialization.jsonObject(with: Data(line.dropFirst(prefix.count))) as? [String: Any],
                  validEngineEvent(event) else {
                return reject("Finn's engine sent an invalid desktop protocol event.")
            }
            events.append(event)
        }
        let remainder = chunk[segmentStart...]
        guard remainder.count <= maxFrameBytes - buffer.count else {
            return reject("Finn's engine sent an oversized desktop protocol frame.")
        }
        buffer.append(contentsOf: remainder)
        return EngineDecodeBatch(events: events, fatalError: nil)
    }

    private func reject(_ message: String) -> EngineDecodeBatch {
        buffer.removeAll()
        failed = true
        return EngineDecodeBatch(events: [], fatalError: message)
    }

    private func validEngineEvent(_ value: [String: Any]) -> Bool {
        guard let event = value["event"] as? String else { return false }
        let taskID = value["task_id"] as? String
        switch event {
        case "ready":
            guard value["protocol"] is Int, value["version"] is String,
                  value["assistant_models"] is [String],
                  let providers = value["providers"] as? [String] else { return false }
            return providers.count == DesktopProvider.allCases.count
                && Set(providers) == Set(DesktopProvider.allCases.map(\.rawValue))
        case "configuration_checking":
            return Set(value.keys) == ["event", "provider"]
                && (value["provider"] as? String).flatMap(DesktopProvider.init(rawValue:)) != nil
        case "configured":
            guard Set(value.keys) == ["event", "provider", "model", "reasoning", "privacy", "tools", "vision"],
                  let providerValue = value["provider"] as? String,
                  let provider = DesktopProvider(rawValue: providerValue),
                  let model = value["model"] as? String, validFinnLocalModel(model),
                  let reasoning = value["reasoning"] as? String,
                  value["tools"] as? Bool == true,
                  let vision = value["vision"] as? String,
                  vision == "declared" || vision == "not_declared" else { return false }
            let privacy = value["privacy"] as? String
            return privacy == (provider == .openrouter ? "strict" : "local_loopback")
                && (provider == .openrouter
                    ? supportedReasoningEfforts.contains(reasoning)
                    : reasoning == "not_requested")
        case "started": return taskID != nil
        case "activity", "delta": return taskID != nil && value["text"] is String
        case "step": return visibleTaskStep(from: value, envelope: true) != nil
        case "receipt": return visibleTaskReceipt(from: value) != nil
        case "confirmation": return taskID != nil && value["id"] is Int && value["question"] is String
        case "result":
            return taskID != nil && value["answer"] is String && value["model"] is String
                && value["tokens"] is NSNumber && value["elapsed_ms"] is NSNumber
                && value["tool_calls"] is NSNumber && value["tool_errors"] is NSNumber
        case "failed", "notice", "error", "fatal":
            return value["message"] is String && (value["task_id"] == nil || taskID != nil)
        case "cancelled":
            return taskID != nil && value["message"] is String
                && Set(value.keys) == ["event", "task_id", "message"]
        case "reset": return true
        default: return false
        }
    }
}

final class EngineConnection {
    private var process: Process?
    private var input: FileHandle?
    private let queue = DispatchQueue(label: "org.finnagent.engine-output")
    private var intentionalStop = false
    var onEvent: (([String: Any]) -> Void)?
    var onExit: (() -> Void)?
    var onProtocolFailure: ((String) -> Void)?

    func start(mailSender: String) throws {
        stop()
        intentionalStop = false
        let engine = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/finn-engine")
        guard FileManager.default.isExecutableFile(atPath: engine.path) else {
            throw NSError(domain: "Finn", code: 1, userInfo: [NSLocalizedDescriptionKey: "The bundled Finn engine is missing. Reinstall the app."])
        }
        let child = Process()
        let incoming = Pipe(), outgoing = Pipe(), errors = Pipe()
        child.executableURL = engine
        child.arguments = ["--desktop"]
        // Finder launches should behave identically to Terminal launches.
        // Inherited development overrides and credentials cannot change app behavior.
        var environment = ProcessInfo.processInfo.environment.filter {
            !$0.key.hasPrefix("FINN_") && !$0.key.hasPrefix("OPENROUTER_")
        }
        environment["HOME"] = FileManager.default.homeDirectoryForCurrentUser.path
        environment["NO_COLOR"] = "1"
        if !mailSender.isEmpty { environment["FINN_MAIL_SENDER"] = mailSender }
        child.environment = environment
        child.currentDirectoryURL = FileManager.default.homeDirectoryForCurrentUser
        child.standardInput = incoming
        child.standardOutput = outgoing
        child.standardError = errors
        let decoder = EngineFrameDecoder()
        outgoing.fileHandleForReading.readabilityHandler = { [weak self, weak child] handle in
            let chunk = handle.availableData
            guard !chunk.isEmpty else { handle.readabilityHandler = nil; return }
            self?.queue.async { [weak self, weak child] in
                let result = decoder.receive(chunk)
                DispatchQueue.main.async { [weak self, weak child] in
                    guard let self, let child, self.process === child else { return }
                    if let message = result.fatalError {
                        self.onProtocolFailure?(message)
                        return
                    }
                    for event in result.events { self.onEvent?(event) }
                }
            }
        }
        // Drain stderr without persisting potentially sensitive provider diagnostics.
        errors.fileHandleForReading.readabilityHandler = { handle in
            if handle.availableData.isEmpty { handle.readabilityHandler = nil }
        }
        child.terminationHandler = { [weak self] terminated in
            DispatchQueue.main.async {
                guard let self, self.process === terminated, !self.intentionalStop else { return }
                self.input = nil
                self.onExit?()
            }
        }
        try child.run()
        process = child
        input = incoming.fileHandleForWriting
    }

    func send(_ command: [String: Any]) throws {
        guard let input, process?.isRunning == true else {
            throw NSError(domain: "Finn", code: 2, userInfo: [NSLocalizedDescriptionKey: "The Finn engine stopped. Reconnect in Settings."])
        }
        var data = try JSONSerialization.data(withJSONObject: command)
        data.append(10)
        try input.write(contentsOf: data)
    }

    func stop() {
        intentionalStop = true
        try? input?.close()
        input = nil
        if let process, process.isRunning { process.terminate() }
        process = nil
    }
    deinit { stop() }
}

func validFinnMailSenderAddress(_ value: String) -> Bool {
    func isLetterOrDigit(_ byte: UInt8) -> Bool {
        (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte)
    }

    guard value.isEmpty == false, value.utf8.count <= 254,
          value.unicodeScalars.allSatisfy({ $0.isASCII }) else { return false }
    let addressParts = value.split(separator: "@", omittingEmptySubsequences: false)
    guard addressParts.count == 2 else { return false }
    let local = addressParts[0]
    let domain = addressParts[1]
    let localSymbols = Set("!#$%&'*+-/=?^_`{|}~.".utf8)
    guard local.isEmpty == false, local.utf8.count <= 64,
          local.first != ".", local.last != ".", local.contains("..") == false,
          local.utf8.allSatisfy({ isLetterOrDigit($0) || localSymbols.contains($0) }) else {
        return false
    }
    let labels = domain.split(separator: ".", omittingEmptySubsequences: false)
    guard domain.utf8.count <= 253, labels.count >= 2 else { return false }
    return labels.allSatisfy { label in
        label.isEmpty == false && label.utf8.count <= 63
            && label.first != "-" && label.last != "-"
            && label.utf8.allSatisfy({ isLetterOrDigit($0) || $0 == 45 })
    }
}

enum ModelSwitchChoice {
    case newChat, continueCopy, cancel

    static func forConfiguration(currentProvider: DesktopProvider, currentModel: String,
                                 nextProvider: DesktopProvider, nextModel: String, hasMessages: Bool,
                                 ask: (String) -> ModelSwitchChoice) -> ModelSwitchChoice {
        guard hasMessages, currentProvider == .openrouter, nextProvider == .openrouter,
              currentModel != nextModel else { return .newChat }
        return ask(nextModel)
    }

    @MainActor static func ask(about model: String) -> ModelSwitchChoice {
        let alert = NSAlert()
        alert.messageText = "Switch to \(model)?"
        alert.informativeText = "Start a new chat, or continue in a copy of this one. Your original stays in Your chats. If you continue, your next message sends earlier user messages and their saved Finn replies to OpenRouter and the provider serving \(model). This can include file paths and private information in those messages."
        let fresh = alert.addButton(withTitle: "Start New Chat")
        fresh.keyEquivalent = "\r"
        alert.addButton(withTitle: "Continue in a Copy")
        alert.addButton(withTitle: "Cancel").keyEquivalent = "\u{1b}"
        switch alert.runModal() {
        case .alertFirstButtonReturn: return .newChat
        case .alertSecondButtonReturn: return .continueCopy
        default: return .cancel
        }
    }

    func nextChat(from messages: [ChatMessage], model: String) -> SavedChat? {
        switch self {
        case .newChat: return SavedChat(id: UUID(), updated: Date(), messages: [])
        case .continueCopy: return SavedChat(id: UUID(), updated: Date(), messages: messages, continuationModel: model)
        case .cancel: return nil
        }
    }
}

struct PendingProviderConfiguration {
    let provider: DesktopProvider
    let model: String
    let reasoning: String
    let baseURL: String
    let vision: Bool
    let key: String
    let mailSender: String
    var chatChoice: ModelSwitchChoice = .newChat

    var command: [String: Any] {
        switch provider {
        case .openrouter:
            return ["command": "configure", "provider": provider.rawValue, "api_key": key,
                    "model": model, "reasoning": reasoning]
        case .local:
            return ["command": "configure", "provider": provider.rawValue, "base_url": baseURL,
                    "model": model, "vision": vision]
        }
    }
}

func finnConfigurationMatches(_ event: [String: Any], expected: PendingProviderConfiguration) -> Bool {
    guard event["provider"] as? String == expected.provider.rawValue,
          event["model"] as? String == expected.model,
          event["tools"] as? Bool == true,
          let vision = event["vision"] as? String,
          vision == (expected.provider == .local && !expected.vision ? "not_declared" : "declared") else {
        return false
    }
    if expected.provider == .openrouter {
        return event["privacy"] as? String == "strict"
            && event["reasoning"] as? String == expected.reasoning
    }
    return event["privacy"] as? String == "local_loopback"
        && event["reasoning"] as? String == "not_requested"
}

@MainActor final class FinnModel: ObservableObject {
    @Published var messages: [ChatMessage] = []
    @Published private(set) var savedChats: [SavedChat] = []
    private(set) var chatID = UUID()
    private(set) var continuationModel: String?
    private var needsHistory = false

    func openChat(_ chat: SavedChat) {
        guard !busy, !checkingConnection, chat.id != chatID else { return }
        do { try persistConversation() }
        catch { self.error = "Could not save this chat: " + error.localizedDescription; return }
        chatID = chat.id
        continuationModel = chat.continuationModel
        messages = chat.reopenedMessages
        needsHistory = true
        prompt = ""; selectedPaths = []; error = nil; taskID = nil; answerID = nil
    }
    private let historyDirectory = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        .appendingPathComponent("FinnAgent/Conversations", isDirectory: true)

    func deleteChat(_ id: UUID) throws {
        if id == chatID {
            guard !busy && !checkingConnection else { return }
            if connected { try engine.send(["command": "reset"]) }
        }
        let url = historyDirectory.appendingPathComponent(id.uuidString).appendingPathExtension("json")
        if FileManager.default.fileExists(atPath: url.path) {
            try FileManager.default.trashItem(at: url, resultingItemURL: nil)
        }
        savedChats.removeAll { $0.id == id }
        if chatID == id { clearConversation() }
    }

    private func persistConversation() throws {
        guard !messages.isEmpty else { return }
        let chat = SavedChat(id: chatID, updated: Date(), messages: messages, continuationModel: continuationModel, pendingAnswerID: answerID)
        try chat.write(in: historyDirectory)
        savedChats.removeAll { $0.id == chat.id }
        savedChats.insert(chat, at: 0)
    }

    private func checkpointChat() {
        do { try persistConversation() }
        catch { self.error = "Could not save this chat: " + error.localizedDescription }
    }

    @Published var prompt = ""
    @Published var activity = "Choose a provider in Settings to get started"
    @Published var busy = false
    @Published var connected = false
    @Published var checkingConnection = false
    let playTranslation = PlayTranslationJob()
    @Published var translationPresented = false
    @Published var settingsPresented = false
    @Published var keyEntry = ""
    @Published var hasSavedKey = false
    @Published var error: String?
    @Published var approval: PendingApproval?
    @Published var provider: DesktopProvider
    @Published var model: String
    @Published var openRouterModel: String
    @Published var localModel: String
    @Published var localBaseURL: String
    @Published var localVision: Bool
    @Published var reasoning: String = UserDefaults.standard.string(forKey: "reasoningEffort") ?? "medium"
    @Published var mailSender: String = UserDefaults.standard.string(forKey: "mailSender") ?? ""
    @Published var selectedPaths: [SelectedTaskPath] = []
    private var taskID: String?
    private var answerID: UUID?
    private var activeKey = ""
    private var pendingConfiguration: PendingProviderConfiguration?
    private let engine = EngineConnection()
    let version = Bundle.main.object(forInfoDictionaryKey: "FinnReleaseVersion") as? String ?? "1.0.0-rc.2"

    init() {
        let defaults = UserDefaults.standard
        let savedProvider = DesktopProvider(rawValue: defaults.string(forKey: "assistantProvider") ?? "") ?? .openrouter
        let legacyModel = defaults.string(forKey: "assistantModel")
        let savedOpenRouterModel = defaults.string(forKey: "openRouterModel") ?? legacyModel ?? defaultOpenRouterModel
        let savedLocalModel = defaults.string(forKey: "localModel") ?? ""
        provider = savedProvider
        openRouterModel = savedOpenRouterModel
        localModel = savedLocalModel
        localBaseURL = defaults.string(forKey: "localBaseURL") ?? defaultLocalBaseURL
        localVision = defaults.object(forKey: "localVision") as? Bool ?? false
        model = savedProvider == .openrouter ? savedOpenRouterModel : savedLocalModel
        do {
            savedChats = try SavedChat.load(from: historyDirectory)
            if let latest = savedChats.first, latest.pendingAnswerID != nil || latest.messages.last?.receiptStatus == .cancelled || latest.messages.last?.receiptStatus == .failed {
                openChat(latest)
            }
        }
        catch { self.error = "Could not load chat history: " + error.localizedDescription }
        engine.onEvent = { [weak self] in self?.handle($0) }
        engine.onProtocolFailure = { [weak self] in self?.protocolFailure($0) }
        engine.onExit = { [weak self] in
            guard let self else { return }
            if self.busy {
                self.markAnswerIncomplete()
                self.setAnswer("Task interrupted before completion.")
                self.checkpointChat()
                self.needsHistory = true
            }
            self.connected = false; self.busy = false; self.checkingConnection = false
            self.pendingConfiguration = nil; self.approval = nil
            self.taskID = nil; self.answerID = nil
            self.activity = "Engine stopped"
            self.error = "Finn's engine stopped. Completed actions may remain in place. Reconnect in Settings before trying again."
        }
        do {
            if let key = try FinnKeychain.load(), !key.isEmpty {
                activeKey = key; hasSavedKey = true
            }
            if provider == .local, !localModel.isEmpty {
                try launchEngine()
            } else if provider == .openrouter, hasSavedKey {
                try launchEngine()
            } else {
                settingsPresented = true
            }
        } catch { self.error = error.localizedDescription; settingsPresented = true }
    }

    private func launchEngine(mailSender candidateMailSender: String? = nil) throws {
        connected = false
        activity = "Starting Finn…"
        try engine.start(mailSender: candidateMailSender ?? mailSender)
    }

    func connect(provider candidateProvider: DesktopProvider, openRouterModel candidateOpenRouterModel: String,
                 localModel candidateLocalModel: String, localBaseURL candidateLocalBaseURL: String,
                 localVision candidateLocalVision: Bool, reasoning candidateReasoning: String,
                 mailSender candidateMailSender: String) {
        guard !busy, !checkingConnection else { return }
        let enteredKey = keyEntry.trimmingCharacters(in: .whitespacesAndNewlines)
        let key = enteredKey.isEmpty ? activeKey : enteredKey
        if candidateProvider == .openrouter {
            guard !key.isEmpty else { error = "Paste your OpenRouter API key first."; return }
            guard key.utf8.count <= 4096,
                  !key.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains) else {
                error = "The key contains invalid characters."; return
            }
        }
        let candidateModel = (candidateProvider == .openrouter ? candidateOpenRouterModel : candidateLocalModel)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if candidateProvider == .openrouter {
            guard candidateModel.contains("/"), candidateModel.utf8.count <= 200,
                  !candidateModel.unicodeScalars.contains(where: CharacterSet.whitespacesAndNewlines.contains) else {
                error = "Enter an OpenRouter model ID such as moonshotai/kimi-k3."; return
            }
        } else if !validFinnLocalModel(candidateModel) {
            error = "Enter the exact model ID loaded in your local server."; return
        }
        let candidateBaseURL = candidateLocalBaseURL.trimmingCharacters(in: .whitespacesAndNewlines)
        if candidateProvider == .local, !validFinnLocalBaseURL(candidateBaseURL) {
            error = "Enter an HTTP or HTTPS endpoint on this Mac using localhost, 127.x.x.x, or [::1]."; return
        }
        let candidateMailSender = candidateMailSender.trimmingCharacters(in: .whitespacesAndNewlines)
        guard candidateMailSender.isEmpty || validFinnMailSenderAddress(candidateMailSender) else {
            error = "Enter a complete Apple Mail sender address, or leave it empty to disable sending."; return
        }
        guard supportedReasoningEfforts.contains(candidateReasoning) else {
            error = "Choose a supported reasoning effort."; return
        }
        let choice = ModelSwitchChoice.forConfiguration(
            currentProvider: provider, currentModel: model, nextProvider: candidateProvider,
            nextModel: candidateModel, hasMessages: !messages.isEmpty, ask: ModelSwitchChoice.ask
        )
        guard choice != .cancel else { return }
        error = nil; checkingConnection = true; connected = false
        pendingConfiguration = PendingProviderConfiguration(
            provider: candidateProvider, model: candidateModel, reasoning: candidateReasoning,
            baseURL: candidateBaseURL, vision: candidateLocalVision,
            key: candidateProvider == .openrouter ? key : "", mailSender: candidateMailSender, chatChoice: choice
        )
        do {
            activity = "Preparing connection check…"
            try launchEngine(mailSender: candidateMailSender)
        } catch {
            pendingConfiguration = nil
            checkingConnection = false
            self.error = error.localizedDescription
        }
    }

    func forgetKey() {
        guard !busy, !checkingConnection else { return }
        do {
            try FinnKeychain.delete()
            activeKey = ""; keyEntry = ""; hasSavedKey = false
            if provider == .openrouter {
                engine.stop()
                connected = false
                activity = "Connect your OpenRouter key to get started"
            }
        } catch { self.error = error.localizedDescription }
    }

    var providerSummary: String { "\(provider.shortName) · \(model)" }
    var requestFootnote: String {
        provider == .openrouter
            ? "⌘ Return to send · Add files or a folder with the attachment menu · Requests use your OpenRouter credits"
            : "⌘ Return to send · Add files or a folder with the attachment menu · Model requests use your local endpoint"
    }

    func submit() {
        let rawPrompt = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !busy, !rawPrompt.isEmpty else { return }
        if let intent = PlayTranslationIntent.parse(rawPrompt, selections: selectedPaths) {
            if !playTranslation.running {
                playTranslation.apply(intent)
                if intent.source == .kindle && playTranslation.canStart { playTranslation.start() }
                prompt = ""
                selectedPaths = []
            }
            translationPresented = true
            return
        }
        guard connected else { return }
        guard let text = finnTaskText(prompt: rawPrompt, selectedPaths: selectedPaths) else {
            error = "One selected path contains unsupported control characters. Remove it or rename it before sending."
            return
        }
        guard finnTaskFitsLimit(text) else { error = "Shorten your request to at most 64 KB, including selected paths."; return }
        let id = UUID().uuidString
        let answer = ChatMessage(role: "assistant", text: "")
        let userMessage = ChatMessage(role: "user", text: text)
        messages.append(userMessage)
        messages.append(answer)
        answerID = answer.id; taskID = id
        busy = true; activity = "Thinking…"; error = nil
        do {
            try persistConversation()
            var command = ["command": needsHistory ? "resume_task" : "task", "id": id, "text": text, "chat": chatID.uuidString]
            if needsHistory { command["boundary"] = userMessage.id.uuidString }
            try engine.send(command)
            prompt = ""; selectedPaths = []
        } catch { fail(error.localizedDescription) }
    }

    func chooseFiles() {
        guard !busy else { return }
        let panel = NSOpenPanel()
        panel.title = "Choose files for Finn"
        panel.message = "Select up to \(maxSelectedTaskFiles) files. This replaces any current selection, and exact paths will be included in your task."
        panel.prompt = "Choose"
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = true
        panel.resolvesAliases = true
        guard panel.runModal() == .OK else { return }
        let unique = Array(Set(panel.urls.map { $0.standardizedFileURL.path })).sorted()
        guard unique.count <= maxSelectedTaskFiles else {
            error = "Choose no more than \(maxSelectedTaskFiles) files for one task."
            return
        }
        let paths = unique.map { SelectedTaskPath(path: $0, kind: .file) }
        guard paths.allSatisfy({ validFinnTaskPath($0.path) }) else {
            error = "A selected filename contains unsupported control characters. Rename it before adding it to Finn."
            return
        }
        selectedPaths = paths
        error = nil
    }

    func chooseFolder() {
        guard !busy else { return }
        let panel = NSOpenPanel()
        panel.title = "Choose a folder for Finn"
        panel.message = "Choose one folder. This replaces any current selection, and its exact path will be included in your task."
        panel.prompt = "Choose"
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = false
        panel.resolvesAliases = true
        guard panel.runModal() == .OK, let url = panel.url?.standardizedFileURL else { return }
        let selection = SelectedTaskPath(path: url.path, kind: .folder)
        guard validFinnTaskPath(selection.path) else {
            error = "The selected folder name contains unsupported control characters. Rename it before adding it to Finn."
            return
        }
        selectedPaths = [selection]
        error = nil
    }

    func removeSelectedPath(_ selection: SelectedTaskPath) {
        guard !busy else { return }
        selectedPaths.removeAll { $0.id == selection.id }
    }

    func cancel() {
        guard busy, let taskID else { return }
        do {
            try engine.send(["command": "cancel", "id": taskID])
            approval = nil; activity = "Stopping…"
        } catch { fail(error.localizedDescription) }
    }

    func confirm(_ approved: Bool) {
        guard let approval else { return }
        do { try engine.send(["command": "confirm", "task_id": approval.taskID, "id": approval.id, "approved": approved]) }
        catch { fail(error.localizedDescription) }
        self.approval = nil
    }

    func newConversation() {
        guard !busy, !checkingConnection else { return }
        do {
            try persistConversation()
            try engine.send(["command": "reset"])
            clearConversation()
        } catch { fail(error.localizedDescription) }
    }

    private func clearConversation() {
        chatID = UUID()
        continuationModel = nil
        needsHistory = false
        messages.removeAll(); error = nil; taskID = nil; answerID = nil
        prompt = ""; selectedPaths = []
        if connected { activity = "Ready" }
    }

    private func setAnswer(_ text: String, append: Bool = false) {
        guard let index = messages.firstIndex(where: { $0.id == answerID }) else { return }
        if append { messages[index].text += text } else { messages[index].text = text }
    }

    private func markRunningStepsUncertain() {
        guard let index = messages.firstIndex(where: { $0.id == answerID }) else { return }
        for stepIndex in messages[index].steps.indices where messages[index].steps[stepIndex].status == .running {
            messages[index].steps[stepIndex].status = .uncertain
        }
    }

    private func markAnswerIncomplete() {
        markRunningStepsUncertain()
        guard let index = messages.firstIndex(where: { $0.id == answerID }) else { return }
        messages[index].receiptStatus = .failed
    }

    private func applyStep(_ event: [String: Any]) -> Bool {
        guard let incoming = visibleTaskStep(from: event, envelope: true),
              let messageIndex = messages.firstIndex(where: { $0.id == answerID }) else { return false }
        guard messages[messageIndex].receiptStatus == nil else { return false }
        var steps = messages[messageIndex].steps
        if let offset = steps.firstIndex(where: { $0.index == incoming.index }) {
            let current = steps[offset]
            guard current.kind == incoming.kind, current.title == incoming.title,
                  current.artifact == incoming.artifact,
                  current.status == .running || current == incoming else { return false }
            steps[offset] = incoming
        } else {
            guard incoming.index == steps.count + 1, incoming.status == .running,
                  steps.count < maxVisibleTaskSteps else { return false }
            steps.append(incoming)
        }
        messages[messageIndex].steps = steps
        if incoming.kind == .write && incoming.status.isTerminal { checkpointChat() }
        activity = incoming.status == .running ? incoming.title : "\(incoming.title): \(incoming.status.displayName)"
        return true
    }

    private func applyReceipt(_ event: [String: Any]) -> Bool {
        guard let (receiptStatus, receiptSteps, truncated) = visibleTaskReceipt(from: event),
              let messageIndex = messages.firstIndex(where: { $0.id == answerID }) else { return false }
        guard messages[messageIndex].receiptStatus == nil else { return false }
        let currentSteps = messages[messageIndex].steps
        guard currentSteps.count == receiptSteps.count else { return false }
        for (current, terminal) in zip(currentSteps, receiptSteps) {
            guard current.index == terminal.index, current.kind == terminal.kind,
                  current.title == terminal.title,
                  current.artifact == terminal.artifact,
                  current.status == .running || current.status == terminal.status else { return false }
        }
        messages[messageIndex].steps = receiptSteps
        messages[messageIndex].receiptStatus = receiptStatus
        messages[messageIndex].receiptTruncated = truncated
        return true
    }

    private func hasReceipt(_ expected: TaskReceiptStatus) -> Bool {
        guard let index = messages.firstIndex(where: { $0.id == answerID }) else { return false }
        return messages[index].receiptStatus == expected
    }

    private func activeConfiguration() -> PendingProviderConfiguration? {
        if provider == .openrouter {
            guard !activeKey.isEmpty else { return nil }
            return PendingProviderConfiguration(
                provider: .openrouter, model: openRouterModel, reasoning: reasoning,
                baseURL: "", vision: true, key: activeKey, mailSender: mailSender
            )
        }
        guard !localModel.isEmpty else { return nil }
        return PendingProviderConfiguration(
            provider: .local, model: localModel, reasoning: reasoning,
            baseURL: localBaseURL, vision: localVision, key: "", mailSender: mailSender
        )
    }

    private func commit(_ configuration: PendingProviderConfiguration) throws {
        if configuration.provider == .openrouter {
            try FinnKeychain.save(configuration.key)
            activeKey = configuration.key
            keyEntry = ""
            hasSavedKey = true
            openRouterModel = configuration.model
            UserDefaults.standard.set(openRouterModel, forKey: "openRouterModel")
            reasoning = configuration.reasoning
            UserDefaults.standard.set(reasoning, forKey: "reasoningEffort")
        } else {
            keyEntry = ""
            localModel = configuration.model
            localBaseURL = configuration.baseURL
            localVision = configuration.vision
            UserDefaults.standard.set(localModel, forKey: "localModel")
            UserDefaults.standard.set(localBaseURL, forKey: "localBaseURL")
            UserDefaults.standard.set(localVision, forKey: "localVision")
        }
        provider = configuration.provider
        model = configuration.model
        mailSender = configuration.mailSender
        // Preserve the cloud selection before the legacy active-model key is
        // overwritten by a first successful local configuration.
        UserDefaults.standard.set(openRouterModel, forKey: "openRouterModel")
        UserDefaults.standard.set(provider.rawValue, forKey: "assistantProvider")
        UserDefaults.standard.set(model, forKey: "assistantModel")
        UserDefaults.standard.set(mailSender, forKey: "mailSender")
    }

    private func handle(_ event: [String: Any]) {
        if let incoming = event["task_id"] as? String, incoming != taskID { return }
        switch event["event"] as? String {
        case "ready":
            guard event["protocol"] as? Int == 6 else {
                protocolFailure("This Finn app and its engine use incompatible protocol versions.")
                return
            }
            guard let configuration = pendingConfiguration ?? activeConfiguration() else {
                checkingConnection = false
                settingsPresented = true
                return
            }
            do { try engine.send(configuration.command) }
            catch { configurationFailed(error.localizedDescription) }
        case "configuration_checking":
            guard let expected = pendingConfiguration ?? activeConfiguration(),
                  event["provider"] as? String == expected.provider.rawValue else {
                protocolFailure("Finn's engine checked an unexpected provider configuration.")
                return
            }
            checkingConnection = true
            activity = expected.provider == .openrouter ? "Checking OpenRouter connection…" : "Checking local model connection…"
        case "configured":
            guard let expected = pendingConfiguration ?? activeConfiguration(),
                  finnConfigurationMatches(event, expected: expected) else {
                protocolFailure("Finn's engine confirmed an unexpected provider configuration.")
                return
            }
            do {
                if pendingConfiguration != nil, let next = expected.chatChoice.nextChat(from: messages, model: expected.model) {
                    try persistConversation()
                    try commit(expected)
                    chatID = next.id
                    continuationModel = next.continuationModel
                    messages = next.messages
                    needsHistory = !messages.isEmpty
                    taskID = nil; answerID = nil
                }
                pendingConfiguration = nil
                checkingConnection = false
                connected = true; activity = "Ready"; error = nil; settingsPresented = false
            } catch {
                engine.stop()
                pendingConfiguration = nil
                checkingConnection = false
                connected = false
                self.error = error.localizedDescription
                settingsPresented = true
            }
        case "started": needsHistory = false
        case "activity": activity = event["text"] as? String ?? "Working…"
        case "delta": setAnswer(event["text"] as? String ?? "", append: true)
        case "step":
            guard applyStep(event) else {
                protocolFailure("Finn's engine sent an inconsistent task step.")
                return
            }
        case "receipt":
            guard applyReceipt(event) else {
                protocolFailure("Finn's engine sent an inconsistent task receipt.")
                return
            }
        case "confirmation":
            if let id = event["id"] as? Int, let taskID {
                approval = PendingApproval(id: id, taskID: taskID, question: event["question"] as? String ?? "Approve this action?")
                activity = "Waiting for your decision"
            }
        case "result":
            guard hasReceipt(.completed) else {
                protocolFailure("Finn's engine did not provide a valid completed-task receipt.")
                return
            }
            setAnswer(event["answer"] as? String ?? "")
            if let index = messages.firstIndex(where: { $0.id == answerID }) {
                let calls = event["tool_calls"] as? Int ?? 0
                let tokens = event["tokens"] as? Int ?? 0
                let seconds = Double(event["elapsed_ms"] as? Int ?? 0) / 1000
                let failures = event["tool_errors"] as? Int ?? 0
                messages[index].summary = "\(calls) tool calls · \(tokens.formatted()) tokens · \(String(format: "%.1f", seconds))s" + (failures > 0 ? " · \(failures) tool issues" : "")
            }
            finish()
        case "failed":
            guard hasReceipt(.failed) else {
                markRunningStepsUncertain()
                protocolFailure("Finn's engine did not provide a valid failed-task receipt.")
                return
            }
            fail(event["message"] as? String ?? "The task could not finish. Try again.")
        case "cancelled":
            guard hasReceipt(.cancelled) else {
                markRunningStepsUncertain()
                protocolFailure("Finn's engine did not provide a valid cancelled-task receipt.")
                return
            }
            setAnswer(event["message"] as? String ?? "Task stopped."); finish()
        case "error":
            let message = event["message"] as? String ?? "Finn encountered an error."
            if checkingConnection || pendingConfiguration != nil { configurationFailed(message) }
            else { fail(message) }
        case "fatal": protocolFailure(event["message"] as? String ?? "Finn's engine protocol failed.")
        case "notice": activity = event["message"] as? String ?? ""
        default: break
        }
    }

    private func finish() { busy = false; approval = nil; taskID = nil; answerID = nil; checkpointChat(); activity = connected ? "Ready" : "Disconnected" }
    private func configurationFailed(_ text: String) {
        pendingConfiguration = nil
        checkingConnection = false
        connected = false
        activity = "Connection check failed"
        error = text
        settingsPresented = true
    }
    private func fail(_ text: String) {
        markAnswerIncomplete()
        error = text
        setAnswer("Task incomplete.\n\n" + text)
        finish()
    }
    private func protocolFailure(_ text: String) {
        engine.stop()
        markAnswerIncomplete()
        setAnswer("Task incomplete.\n\n" + text)
        connected = false; busy = false; checkingConnection = false
        pendingConfiguration = nil; approval = nil; taskID = nil; answerID = nil
        checkpointChat()
        activity = "Finn engine needs a restart"
        error = text + " Restart Finn before continuing."
        settingsPresented = true
    }
    func shutdown() { playTranslation.stop(); checkpointChat(); engine.stop() }

    func exportConversation() {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "Finn conversation.txt"
        panel.canCreateDirectories = true
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            let text = messages.map { message in
                var sections = ["\(message.role == "user" ? "You" : "Finn")\n\(message.text)"]
                if message.role != "user", !message.steps.isEmpty || message.receiptStatus != nil {
                    var record = ["Action record"]
                    record += message.steps.map { step in
                        var line = "\(step.index). \(step.title) [\(step.status.displayName)]"
                        if let artifact = step.artifact, let label = step.artifactLabel {
                            line += "\n   \(label): \(artifact.path)"
                        }
                        return line
                    }
                    if message.receiptTruncated {
                        record.append("Only the first \(maxVisibleTaskSteps) actions are shown.")
                    }
                    sections.append(record.joined(separator: "\n"))
                }
                if !message.summary.isEmpty { sections.append(message.summary) }
                return sections.joined(separator: "\n\n")
            }.joined(separator: "\n\n───\n\n")
            try text.write(to: url, atomically: true, encoding: .utf8)
        } catch { self.error = "Could not save this conversation: \(error.localizedDescription)" }
    }

}

// Semantic defaults observed in the installed ChatGPT package; native SwiftUI rendering.
private enum FinnChatTheme {
    static func color(_ light: UInt32, _ dark: UInt32, scheme: ColorScheme) -> Color {
        let value = scheme == .dark ? dark : light
        return Color(red: Double((value >> 16) & 255) / 255,
                     green: Double((value >> 8) & 255) / 255,
                     blue: Double(value & 255) / 255)
    }
}

private struct FinnChromeButtonStyle: ButtonStyle {
    @Environment(\.isEnabled) private var isEnabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .contentShape(RoundedRectangle(cornerRadius: 10))
            .background(configuration.isPressed ? Color.primary.opacity(0.06) : Color.clear, in: RoundedRectangle(cornerRadius: 10))
            .opacity(!isEnabled ? 0.35 : configuration.isPressed ? 0.55 : 1)
    }
}

// Select the property wrapper explicitly: the standalone toolchain may not ship SwiftUI macros.
private typealias FinnViewState<Value> = SwiftUI.State<Value>

enum PlaySource: String, CaseIterable {
    case file = "File", kindle = "Kindle"
}

struct PlayTranslationIntent {
    let source: PlaySource
    let file: URL?
    let title: String

    static func parse(_ prompt: String, selections: [SelectedTaskPath]) -> Self? {
        let cleaned = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        let text = cleaned.folding(options: [.diacriticInsensitive, .caseInsensitive], locale: Locale(identifier: "el"))
        let isCommand = text == "/translate-play" || text.hasPrefix("/translate-play ")
        let asksToTranslate = text.range(of: #"^(?:please\s+|can you\s+|(?:θα ηθελα|θελω|μπορει[σς]) να\s+(?:μου\s+)?)?(?:translate|μεταφρασε|μεταφρασει[σς]|μεταφραση)(?:\s|$)"#, options: .regularExpression) != nil
        let single = selections.count == 1 && selections[0].kind == .file ? URL(fileURLWithPath: selections[0].path) : nil
        let kindle = text.range(of: #"\bkindle\b"#, options: .regularExpression) != nil
        let play = text.range(of: #"\b(?:play|playscript|θεατρικο|εργο)\b"#, options: .regularExpression) != nil
        guard isCommand || (asksToTranslate && (kindle || play || single != nil)) else { return nil }

        let quoted = cleaned.range(of: #"[«“"]([^»”"]+)[»”"]"#, options: .regularExpression)
            .map { String(cleaned[$0].dropFirst().dropLast()) }
        if isCommand && !kindle && single == nil {
            let argument = String(cleaned.dropFirst("/translate-play".count)).trimmingCharacters(in: .whitespacesAndNewlines)
            let title = quoted ?? argument
            if !title.isEmpty && !title.hasPrefix("/") && !title.hasPrefix("~/") {
                return Self(source: .kindle, file: nil, title: title)
            }
        }
        if kindle {
            var title = quoted ?? ""
            if title.isEmpty {
                // Capture the original title, preserving its spelling and accents.
                let patterns = [
                    #"(?i)(?:\bplay|έργο|εργο|θεατρικό(?:\s+έργο)?)\s+(.+?)\s+(?:(?:from|on|in)\s+(?:my\s+|the\s+)?|(?:που\s+(?:το\s+)?έχω\s+)?(?:από|απο|στο)\s+(?:το\s+)?)(?:Kindle)\b"#,
                    #"(?i)^(?:translate|μετάφρασε)\s+(.+?)\s+(?:from|on|in|από|στο)\s+(?:my\s+|the\s+|το\s+)?Kindle\b"#,
                    #"(?i)Kindle\s*[:–-]\s*(.+)$"#,
                ]
                for pattern in patterns {
                    guard let regex = try? NSRegularExpression(pattern: pattern),
                          let match = regex.firstMatch(in: cleaned, range: NSRange(cleaned.startIndex..., in: cleaned)),
                          let range = Range(match.range(at: 1), in: cleaned) else { continue }
                    title = String(cleaned[range])
                    break
                }
            }
            return Self(source: .kindle, file: nil, title: title.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        let typedPath = quoted ?? cleaned.split(whereSeparator: { $0.isWhitespace })
            .map(String.init).first(where: { $0.hasPrefix("/") && $0 != "/translate-play" || $0.hasPrefix("~/") })
        let file = single ?? typedPath.flatMap { value -> URL? in
            let path = (value as NSString).expandingTildeInPath
            return validFinnTaskPath(path) ? URL(fileURLWithPath: path) : nil
        }
        return Self(source: .file, file: file, title: "")
    }
}

struct PlayJobRecord: Decodable, Equatable, Identifiable {
    let id: String
    let title: String
    let source: String
    let output: String
    var status: String
    let stage: String
    let chunk: Int?
    let total: Int?
    let page: Int?
    let attempt: Int?
    let score: Double?
    var message: String
    let pid: Int32?
    let updated: Double
    let recentMessages: [String]?

    var active: Bool { status == "running" || status == "queued" }

    var statusText: String {
        switch status {
        case "needs_human_review": return "Needs human review"
        case "completed", "done": return "Completed"
        default: return status.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }

    var progressText: String {
        var items = [String]()
        if active && !stage.isEmpty { items.append(stage.capitalized) }
        if let page { items.append("Page \(page)") }
        if let chunk, let total, total > 0 { items.append("Chunk \(chunk) of \(total)") }
        if let attempt, attempt > 1 { items.append("Attempt \(attempt)") }
        if let score { items.append("Score \(score.formatted())/100") }
        return items.joined(separator: " · ")
    }

    var folder: URL? {
        var isDirectory: ObjCBool = false
        guard (output as NSString).isAbsolutePath,
              FileManager.default.fileExists(atPath: output, isDirectory: &isDirectory),
              isDirectory.boolValue else { return nil }
        return URL(fileURLWithPath: output, isDirectory: true)
    }

    static var registry: URL {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Finn/play-jobs", isDirectory: true)
    }

    static func load(from directory: URL) -> [Self] {
        let files = (try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: [.fileSizeKey, .isRegularFileKey], options: .skipsHiddenFiles)) ?? []
        let decoder = JSONDecoder()
        let jobs = files.compactMap { file -> Self? in
            guard file.pathExtension == "json",
                  let attributes = try? file.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey]),
                  attributes.isRegularFile == true, let size = attributes.fileSize, size < 262144,
                  let data = try? Data(contentsOf: file), var job = try? decoder.decode(Self.self, from: data),
                  let uuid = UUID(uuidString: job.id),
                  UUID(uuidString: file.deletingPathExtension().lastPathComponent) == uuid else { return nil }
            if job.active && !job.hasOwner(in: file) {
                // Finishing writes the terminal record before releasing its lock.
                if let finalData = try? Data(contentsOf: file), let final = try? decoder.decode(Self.self, from: finalData),
                   final.id == job.id, !final.active { return final }
                job.status = "interrupted"
                job.message = "The runner stopped before recording a final result."
            }
            return job
        }
        return jobs.sorted {
            if $0.active != $1.active { return $0.active }
            if $0.updated != $1.updated { return $0.updated > $1.updated }
            return $0.id < $1.id
        }
    }

    private func hasOwner(in file: URL) -> Bool {
        guard let pid, pid > 1, kill(pid, 0) == 0 || errno == EPERM else { return false }
        let lockPath = file.deletingPathExtension().appendingPathExtension("lock").path
        let descriptor = open(lockPath, O_RDONLY | O_NOFOLLOW)
        guard descriptor >= 0 else { return false }
        defer { close(descriptor) }
        if flock(descriptor, LOCK_SH | LOCK_NB) == 0 { return false }
        return errno == EWOULDBLOCK
    }
}

@MainActor final class PlayTranslationJob: ObservableObject {
    @Published var source: PlaySource = .file { didSet { if source != oldValue { clearPreviousRun() } } }
    @Published var file: URL? { didSet { if file != oldValue { clearPreviousRun() } } }
    @Published var title = "" { didSet { if title != oldValue { clearPreviousRun() } } }
    @Published var destination: URL? { didSet { if destination != oldValue { clearPreviousRun() } } }
    @Published private(set) var progress: [String] = []
    @Published private(set) var status = ""
    @Published private(set) var result: URL?
    @Published private(set) var running = false
    @Published private(set) var stopping = false
    private var process: Process?
    var runnerPID: Int32? { process?.processIdentifier }

    var outputParent: URL? {
        if let destination { return destination }
        guard source == .kindle else { return nil }
        return FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first?
            .appendingPathComponent("Finn Translations", isDirectory: true)
    }

    var canStart: Bool {
        !running && outputParent != nil && (source == .file ? file != nil : !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }

    static func childEnvironment(_ inherited: [String: String], home: String) -> [String: String] {
        let permitted = ["TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "CODEX_HOME", "USER", "LOGNAME",
                         "SSL_CERT_FILE", "SSL_CERT_DIR", "NODE_EXTRA_CA_CERTS"]
        var result = inherited.filter { permitted.contains($0.key) }
        let inheritedPaths = (inherited["PATH"] ?? "").split(separator: ":").map(String.init).filter { $0.hasPrefix("/") }
        let paths = inheritedPaths + ["/opt/homebrew/bin", "/usr/local/bin", home + "/.local/bin",
                                    home + "/.cargo/bin", "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin",
                                    "/Applications/Codex.app/Contents/Resources", "/usr/bin", "/bin", "/usr/sbin", "/sbin"]
        var seen = Set<String>()
        result["PATH"] = paths.filter { seen.insert($0).inserted }.joined(separator: ":")
        result["HOME"] = home
        result["PYTHONIOENCODING"] = "utf-8"
        return result
    }

    private func clearPreviousRun() {
        guard !running else { return }
        progress = []; status = ""; result = nil
    }

    func apply(_ intent: PlayTranslationIntent) {
        guard !running else { return }
        source = intent.source; file = intent.file; title = intent.title
        progress = []; status = ""; result = nil
    }

    func start(resource: URL? = Bundle.main.resourceURL?.appendingPathComponent("play_translation/run.py")) {
        guard canStart, let destination = outputParent else { return }
        if self.destination == nil {
            do { try FileManager.default.createDirectory(at: destination, withIntermediateDirectories: true) }
            catch { status = error.localizedDescription; return }
        }
        guard let resource, FileManager.default.fileExists(atPath: resource.path) else {
            status = "The play translation runner is missing. Reinstall Finn."; return
        }
        let child = Process()
        let pipe = Pipe()
        let python = ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"]
            .first { FileManager.default.isExecutableFile(atPath: $0) }
        guard let python else { status = "Install Python 3 to run the translation skill."; return }
        child.executableURL = URL(fileURLWithPath: python)
        let input: [String]
        if source == .file {
            guard let file else { return }
            input = ["--file", file.path]
        } else {
            input = ["--kindle", title.trimmingCharacters(in: .whitespacesAndNewlines)]
        }
        child.arguments = ["-u", resource.path] + input + ["--output", destination.path]
        child.environment = Self.childEnvironment(ProcessInfo.processInfo.environment, home: FileManager.default.homeDirectoryForCurrentUser.path)
        child.standardInput = FileHandle.nullDevice
        child.standardOutput = pipe; child.standardError = pipe
        result = nil; progress = []; stopping = false
        do { try child.run() } catch { status = error.localizedDescription; return }
        process = child; running = true; status = source == .kindle ? "Opening Kindle…" : "Reading the play…"
        // Drain through EOF before interpreting the exit status so the final report or
        // actionable error is already visible. Keep complete UTF-8 lines across reads.
        DispatchQueue.global(qos: .utility).async { [weak self] in
            var buffer = Data()
            let reader = pipe.fileHandleForReading
            func deliver(_ bytes: Data) {
                let line = String(decoding: bytes.suffix(8192), as: UTF8.self)
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.process === child, !line.isEmpty else { return }
                    self.receive(line, parent: destination)
                }
            }
            while true {
                let data = reader.availableData
                if data.isEmpty { break }
                buffer.append(data)
                while let newline = buffer.firstIndex(of: 10) {
                    deliver(Data(buffer[..<newline]))
                    buffer.removeSubrange(...newline)
                }
                if buffer.count > 8192 { buffer = Data(buffer.suffix(8192)) }
            }
            if !buffer.isEmpty { deliver(buffer) }
            child.waitUntilExit()
            DispatchQueue.main.async { [weak self] in
                guard let self, self.process === child else { return }
                if self.stopping { self.status = "Translation stopped." }
                else if (child.terminationStatus == 0 || child.terminationStatus == 3) && self.result == nil {
                    self.status = "The runner did not report a valid output folder. Check the selected destination."
                } else if child.terminationStatus == 0 { self.status = "Translation and review complete." }
                else if child.terminationStatus == 3 { self.status = "Translation saved. The assessment flags passages for human review." }
                else { self.status = "Translation stopped with an error." }
                self.running = false; self.stopping = false; self.process = nil
            }
        }
    }

    private func receive(_ line: String, parent: URL) {
        if line.hasPrefix("Output folder: ") {
            let path = String(line.dropFirst("Output folder: ".count))
            let url = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath().standardizedFileURL
            var directory: ObjCBool = false
            if (path as NSString).isAbsolutePath,
               url.deletingLastPathComponent().path == parent.resolvingSymlinksInPath().standardizedFileURL.path,
               FileManager.default.fileExists(atPath: url.path, isDirectory: &directory), directory.boolValue {
                result = url
            }
        }
        if !stopping && !line.hasPrefix("Output folder: ") { status = line }
        progress.append(line)
        if progress.count > 80 { progress.removeFirst() }
    }

    func stop() {
        guard let child = process, child.isRunning else { return }
        stopping = true; status = "Stopping…"
        let pid = child.processIdentifier
        if getpgid(pid) == pid { kill(-pid, SIGTERM) } else { child.terminate() }
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
            guard let self, self.process === child, child.isRunning else { return }
            if getpgid(pid) == pid { kill(-pid, SIGKILL) } else { kill(pid, SIGKILL) }
        }
    }
}

private struct PlayTranslationView: View {
    @ObservedObject var job: PlayTranslationJob
    var backToChat: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Text("Translate a play").font(.title.weight(.semibold))
                Spacer()
                Button("Back to chat", action: backToChat)
            }
            if job.running {
                Text(job.source == .kindle ? job.title : job.file?.lastPathComponent ?? "")
                    .font(.headline).textSelection(.enabled)
            } else {
                Text("Translate into Greek and assess each scene with your signed-in Codex CLI. Source text and reviews are sent to OpenAI through Codex.")
                    .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                VStack(alignment: .leading, spacing: 12) {
                    Picker("Source", selection: $job.source) {
                        ForEach(PlaySource.allCases, id: \.self) { source in Text(source.rawValue).tag(source) }
                    }.pickerStyle(.segmented)
                    if job.source == .file {
                        HStack { Button("Choose play…") { choose(folder: false) }; Text(job.file?.lastPathComponent ?? "PDF, DOCX, Pages or text").lineLimit(1) }
                    } else {
                        TextField("Kindle library title", text: $job.title)
                            .textFieldStyle(.roundedBorder)
                            .onSubmit { if job.canStart { job.start() } }
                        Text("Kindle must remain in front during capture. macOS may ask for Screen Recording or Accessibility access.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    HStack { Button("Choose output folder…") { choose(folder: true) }; Text(job.outputParent?.path ?? "Select a folder for the files").lineLimit(1).truncationMode(.middle) }
                }
            }
            if !job.status.isEmpty {
                HStack(alignment: .firstTextBaseline, spacing: 10) {
                    if job.running { ProgressView().controlSize(.small) }
                    Text(job.status).font(.headline).textSelection(.enabled)
                }
            }
            if !job.progress.isEmpty {
                ScrollViewReader { reader in
                    ScrollView {
                        Text(job.progress.joined(separator: "\n")).font(.system(.body, design: .monospaced))
                            .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                        Color.clear.frame(height: 1).id("end")
                    }
                    .onAppear { reader.scrollTo("end") }
                    .onChange(of: job.progress) { _ in reader.scrollTo("end") }
                }
            } else { Spacer() }
            HStack {
                if let result = job.result { Button("Open output folder") { NSWorkspace.shared.open(result) } }
                Spacer()
                if job.running { Button("Stop", action: job.stop).disabled(job.stopping) }
                else { Button("Translate into Greek") { job.start() }.buttonStyle(.borderedProminent).disabled(!job.canStart) }
            }
        }
        .padding(24)
        .frame(maxWidth: 776, maxHeight: .infinity, alignment: .topLeading)
        .frame(maxWidth: .infinity)
    }

    private func choose(folder: Bool) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = folder; panel.canChooseFiles = !folder
        panel.allowsMultipleSelection = false
        if !folder {
            panel.treatsFilePackagesAsDirectories = false
            panel.allowedContentTypes = ["pdf", "docx", "txt", "pages", "rtf", "md", "odt"].compactMap { UTType(filenameExtension: $0) }
        }
        guard panel.runModal() == .OK, let url = panel.url else { return }
        if folder { job.destination = url } else { job.file = url }
    }
}

private struct TranslationActivityView: View {
    @ObservedObject var job: PlayTranslationJob
    var showRunner: () -> Void
    let records: [PlayJobRecord]
    @FinnViewState<Bool> private var showingHistory = false

    var body: some View {
        VStack(spacing: 0) {
            if job.running && !records.contains(where: { $0.active && $0.pid == job.runnerPID }) {
                HStack {
                    ProgressView().controlSize(.small)
                    Text(job.progress.last ?? job.status).lineLimit(1)
                    Spacer()
                    Button("View translation", action: showRunner)
                }.padding(.horizontal, 20).padding(.vertical, 7)
                Divider()
            } else if let current = records.first {
                HStack(spacing: 10) {
                    if current.active { ProgressView().controlSize(.small) }
                    else { Image(systemName: "theatermasks") }
                    VStack(alignment: .leading, spacing: 2) {
                        Text(current.title).fontWeight(.medium).lineLimit(1)
                        Text([current.statusText, current.progressText, current.message].filter { !$0.isEmpty }.joined(separator: " · "))
                            .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                    }
                    Spacer()
                    Button("Translations") { showingHistory = true }
                        .popover(isPresented: $showingHistory) { history }
                }.padding(.horizontal, 20).padding(.vertical, 7)
                Divider()
            }
        }
    }

    private var history: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Play translations").font(.headline)
                Spacer()
                if job.running { Button("View current run") { showingHistory = false; showRunner() } }
            }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    ForEach(records) { record in
                        VStack(alignment: .leading, spacing: 4) {
                            HStack(alignment: .top) {
                                Text(record.title).fontWeight(.semibold)
                                Spacer()
                                Text(record.statusText).font(.caption)
                            }
                            Text([record.source.capitalized, record.progressText].filter { !$0.isEmpty }.joined(separator: " · "))
                                .font(.caption).foregroundStyle(.secondary)
                            if !record.message.isEmpty { Text(record.message).textSelection(.enabled) }
                            if let folder = record.folder {
                                Button("Show output in Finder") { NSWorkspace.shared.activateFileViewerSelecting([folder]) }
                                    .help(folder.path)
                            }
                        }
                        Divider()
                    }
                }
            }
        }.padding(16).frame(width: 460, height: 320)
    }
}

private struct SavedTranslationView: View {
    let record: PlayJobRecord
    @FinnViewState<String?> private var translation = nil

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(record.title).font(.title.weight(.semibold))
            Text([record.source.capitalized, record.statusText, record.progressText]
                .filter { !$0.isEmpty }.joined(separator: " · ")).foregroundStyle(.secondary)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if let translation {
                        Text(translation).textSelection(.enabled)
                        DisclosureGroup("Run details") { messages }
                    } else { messages }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            if let folder = record.folder {
                HStack {
                    let document = folder.appendingPathComponent("translation.docx")
                    if FileManager.default.fileExists(atPath: document.path) {
                        Button("Open translation") { NSWorkspace.shared.open(document) }
                    }
                    Button("Open output folder") { NSWorkspace.shared.open(folder) }
                }
            }
        }.padding(24).frame(maxWidth: 776, maxHeight: .infinity, alignment: .topLeading)
            .frame(maxWidth: .infinity)
        .task(id: record.folder) {
                guard let url = record.folder?.appendingPathComponent("translation.docx") else { return }
                let text = await Task.detached(priority: .utility) {
                    try? NSAttributedString(url: url, options: [.documentType: NSAttributedString.DocumentType.officeOpenXML], documentAttributes: nil).string
                }.value
                if !Task.isCancelled { translation = text }
            }
    }

    private var messages: some View {
        Text((record.recentMessages ?? [record.message]).joined(separator: "\n")).textSelection(.enabled)
    }
}

struct ContentView: View {
    @EnvironmentObject private var finn: FinnModel
    @Environment(\.colorScheme) private var colorScheme
    @FocusState private var composerFocused: Bool
    @FinnViewState<[PlayJobRecord]> private var records = []
    @FinnViewState<String?> private var selectedTranslationID = nil
    @FinnViewState<Bool> private var sidebarVisible = true
    @FinnViewState<Bool> private var searchPresented = false
    @FinnViewState<String> private var searchText = ""
    @FinnViewState<UUID?> private var scrollTarget: UUID?
    @FinnViewState<UUID?> private var pendingSearchTarget: UUID?
    @FinnViewState<Set<UUID>> private var expandedRecords: Set<UUID> = []
    @FinnViewState<UUID?> private var copiedMessage: UUID?

    private var accent: Color { foreground }
    private var foreground: Color { FinnChatTheme.color(0x1a1c1f, 0xdfdfdf, scheme: colorScheme) }
    private var surface: Color { FinnChatTheme.color(0xffffff, 0x181818, scheme: colorScheme) }
    private var sidebarSurface: Color { FinnChatTheme.color(0xf9f9f9, 0x000000, scheme: colorScheme) }
    private var editorSurface: Color { FinnChatTheme.color(0xededed, 0x212121, scheme: colorScheme) }
    private var elevatedSurface: Color { FinnChatTheme.color(0xffffff, 0x282828, scheme: colorScheme) }
    private var conversationTitle: String {
        guard let text = finn.messages.first(where: { $0.role == "user" })?.text else { return "New chat" }
        let title = String(text.split(separator: "\n", maxSplits: 1).first ?? "New chat")
        return finn.continuationModel.map { "\($0) · \(title)" } ?? title
    }
    private var sendDisabled: Bool {
        finn.prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || (!finn.connected && PlayTranslationIntent.parse(finn.prompt, selections: finn.selectedPaths) == nil)
    }

    var body: some View {
        HStack(spacing: 0) {
            if sidebarVisible { sidebar }
            VStack(spacing: 0) {
                topBar
                if finn.translationPresented, let id = selectedTranslationID, let record = records.first(where: { $0.id == id }) {
                    SavedTranslationView(record: record).id(record.id)
                } else if finn.translationPresented {
                    PlayTranslationView(job: finn.playTranslation) { finn.translationPresented = false }
                } else {
                    TranslationActivityView(job: finn.playTranslation, showRunner: showTranslation, records: records)
                    if finn.messages.isEmpty {
                        emptyConversation
                    } else {
                        transcript
                        composerArea.padding(.bottom, 16)
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(surface)
        }
        .foregroundStyle(foreground)
        .font(.system(size: 14))
        .tint(foreground)
        .frame(minWidth: 760, minHeight: 560)
        .background(surface)
        .task {
            while !Task.isCancelled {
                let latest = await Task.detached(priority: .utility) { PlayJobRecord.load(from: PlayJobRecord.registry) }.value
                if latest != records { records = latest }
                do { try await Task.sleep(nanoseconds: 1_000_000_000) } catch { break }
            }
        }
        .onChange(of: finn.translationPresented) { open in if !open { selectedTranslationID = nil } }
        .onChange(of: finn.busy) { busy in if busy { searchPresented = false } }
        .onChange(of: finn.approval?.id) { approvalID in if approvalID != nil { searchPresented = false } }
        .sheet(isPresented: $searchPresented, onDismiss: finishSearch) { conversationSearch }
        .sheet(isPresented: $finn.settingsPresented) { SettingsView().environmentObject(finn).tint(foreground) }
        .sheet(item: $finn.approval, onDismiss: { finn.confirm(false) }) { request in
            VStack(alignment: .leading, spacing: 20) {
                Label("Review this action", systemImage: "hand.raised").font(.title2.weight(.semibold))
                Text(request.question).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                Text("Approve only if the destination and action match what you requested.").foregroundStyle(.secondary)
                HStack {
                    Button("Decline", role: .cancel) { finn.confirm(false) }.keyboardShortcut(.cancelAction)
                    Spacer()
                    Button("Approve") { finn.confirm(true) }.buttonStyle(.borderedProminent)
                }
            }.padding(28).frame(width: 470).interactiveDismissDisabled()
        }
    }

    private func deleteHistoryEntry(_ action: () throws -> Void) {
        do { try action() }
        catch { NSAlert(error: error).runModal() }
    }

    private func deleteTranslation(_ record: PlayJobRecord) throws {
        guard !record.active else { return }
        let url = PlayJobRecord.registry.appendingPathComponent(record.id).appendingPathExtension("json")
        try FileManager.default.trashItem(at: url, resultingItemURL: nil)
        records.removeAll { $0.id == record.id }
        if selectedTranslationID == record.id {
            selectedTranslationID = nil
            finn.translationPresented = false
        }
    }

    private func showTranslation() {
        selectedTranslationID = nil
        finn.translationPresented = true
    }

    private func newChat() {
        finn.translationPresented = false
        finn.newConversation()
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Spacer()
                Button { sidebarVisible = false } label: {
                    Image(systemName: "sidebar.left").font(.system(size: 17)).frame(width: 30, height: 30)
                }
                .accessibilityLabel("Hide sidebar")
                .help("Hide sidebar")
            }
            .padding(.horizontal, 14).frame(height: 46)
            VStack(alignment: .leading, spacing: 4) {
                sidebarButton("New chat", symbol: "square.and.pencil", action: newChat)
                    .disabled(finn.busy || !finn.connected)
                sidebarButton("Translate a play", symbol: "theatermasks", action: showTranslation)
                    .disabled(finn.busy)
                sidebarButton("Search conversation", symbol: "magnifyingglass") {
                    finn.translationPresented = false; searchText = ""; searchPresented = true
                }
                .disabled(finn.messages.isEmpty || finn.busy)
            }.padding(.horizontal, 8).padding(.top, 12)
            if !records.isEmpty || !finn.savedChats.isEmpty || !finn.messages.isEmpty {
                Text("Your chats").font(.system(size: 12, weight: .medium)).foregroundStyle(.secondary)
                    .padding(.horizontal, 18).padding(.top, 30).padding(.bottom, 8)
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 4) {
                        if !finn.messages.isEmpty {
                            sidebarButton(conversationTitle, symbol: "bubble.left.fill") {
                                finn.translationPresented = false
                                scrollTarget = finn.messages.first?.id
                            }
                            .contextMenu {
                                Button("Delete chat", role: .destructive) { deleteHistoryEntry { try finn.deleteChat(finn.chatID) } }
                                    .disabled(finn.busy || finn.checkingConnection)
                            }
                        }
                        ForEach(records) { record in
                            Button {
                                if record.active && record.pid == finn.playTranslation.runnerPID { showTranslation() }
                                else { selectedTranslationID = record.id; finn.translationPresented = true }
                            } label: {
                                HStack(spacing: 10) {
                                    Image(systemName: "theatermasks").frame(width: 20)
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(record.title).lineLimit(1)
                                        Text(record.statusText + " · " + Date(timeIntervalSince1970: record.updated).formatted(date: .abbreviated, time: .shortened))
                                            .font(.caption).foregroundStyle(.secondary)
                                    }
                                    Spacer(minLength: 0)
                                }.padding(.horizontal, 10).frame(height: 44).contentShape(Rectangle())
                            }
                            .contextMenu {
                                Button("Delete chat", role: .destructive) { deleteHistoryEntry { try deleteTranslation(record) } }
                                    .disabled(record.active)
                            }
                        }
                        ForEach(finn.savedChats.filter { $0.id != finn.chatID }) { chat in
                            sidebarButton(chat.title, symbol: "bubble.left") { finn.translationPresented = false; finn.openChat(chat) }
                                .disabled(finn.busy || finn.checkingConnection)
                                .contextMenu {
                                    Button("Delete chat", role: .destructive) { deleteHistoryEntry { try finn.deleteChat(chat.id) } }
                                }
                        }
                    }.padding(.horizontal, 8)
                }
            }
            Spacer(minLength: 20)
            Button { finn.settingsPresented = true } label: {
                HStack(spacing: 10) {
                    Text("F").font(.system(size: 14, weight: .medium))
                        .frame(width: 30, height: 30)
                        .background(foreground.opacity(0.09), in: Circle())
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Finn").font(.system(size: 13, weight: .medium))
                        Text(finn.connected ? finn.provider.shortName : "Set up your assistant")
                            .font(.system(size: 11)).foregroundStyle(.secondary).lineLimit(1)
                    }
                    Spacer(minLength: 0)
                    Image(systemName: "gearshape").foregroundStyle(.secondary).font(.system(size: 14))
                }.padding(10).contentShape(RoundedRectangle(cornerRadius: 10))
            }
            .disabled(finn.busy)
            .accessibilityLabel("Finn settings")
            .help("Settings · v\(finn.version)")
            .padding(8)
        }
        .buttonStyle(FinnChromeButtonStyle())
        .frame(width: 260)
        .frame(maxHeight: .infinity)
        .background(sidebarSurface)
        .overlay(alignment: .trailing) { Rectangle().fill(foreground.opacity(0.05)).frame(width: 1) }
    }

    private func sidebarButton(_ title: String, symbol: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: symbol).font(.system(size: 16)).frame(width: 20)
                Text(title).font(.system(size: 13, weight: .medium))
                Spacer(minLength: 0)
            }.padding(.horizontal, 10).frame(height: 34).contentShape(RoundedRectangle(cornerRadius: 10))
        }
    }

    private var topBar: some View {
        HStack(spacing: 12) {
            if !sidebarVisible {
                Button { sidebarVisible = true } label: {
                    Image(systemName: "sidebar.left").font(.system(size: 17)).frame(width: 30, height: 30)
                }.help("Show sidebar").accessibilityLabel("Show sidebar")
            }
            Button { finn.settingsPresented = true } label: {
                HStack(spacing: 7) {
                    Text("Finn").font(.system(size: 18, weight: .semibold))
                    Image(systemName: "chevron.down").font(.system(size: 10, weight: .semibold)).foregroundStyle(.secondary)
                }.padding(.vertical, 8)
            }
            .disabled(finn.busy).help("Model and settings").accessibilityLabel("Choose Finn model and settings")
            Spacer(minLength: 12)
            if !finn.messages.isEmpty {
                Button(action: finn.exportConversation) {
                    Label("Save", systemImage: "square.and.arrow.up").font(.system(size: 12, weight: .medium))
                        .padding(.horizontal, 12).padding(.vertical, 7)
                        .overlay(Capsule().strokeBorder(foreground.opacity(0.12)))
                }.disabled(finn.busy).help("Save conversation as text")
            }
            Menu {
                Button("New chat", action: newChat).disabled(finn.busy || !finn.connected)
                Button("Translate a play…", action: showTranslation).disabled(finn.busy)
                Button("Search conversation") { finn.translationPresented = false; searchText = ""; searchPresented = true }
                    .disabled(finn.messages.isEmpty || finn.busy)
                Button("Save conversation…", action: finn.exportConversation).disabled(finn.messages.isEmpty || finn.busy)
                Divider()
                Button("Settings…") { finn.settingsPresented = true }.disabled(finn.busy)
            } label: {
                Image(systemName: "ellipsis").font(.system(size: 18)).frame(width: 30, height: 30)
            }
            .menuStyle(.borderlessButton).fixedSize().accessibilityLabel("Conversation options")
        }
        .buttonStyle(FinnChromeButtonStyle())
        .padding(.leading, sidebarVisible ? 22 : 86).padding(.trailing, 20)
        .frame(height: 46)
    }

    private var emptyConversation: some View {
        VStack(spacing: 0) {
            Spacer(minLength: 30)
            Text("What can I help with?")
                .font(.system(size: 28, weight: .medium)).tracking(-0.6)
                .padding(.bottom, 30)
            composerArea
            HStack(spacing: 8) {
                starter("Find a document", "Find PDF files in my Downloads folder.", "doc.text.magnifyingglass")
                starter("Create a report", "Create a DOCX report on my Desktop titled Weekly Review, with sections for Completed work and Next steps. Verify its text.", "doc.badge.plus")
                starter("Inspect my Mac", "Tell me this Mac's CPU, memory, and available disk space.", "desktopcomputer")
            }.padding(.top, 18).padding(.horizontal, 24)
            Spacer(minLength: 70)
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var transcript: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 30) {
                    ForEach(finn.messages) { message in messageView(message).id(message.id) }
                    Color.clear.frame(height: 1).id("bottom")
                }
                .padding(.horizontal, 28).padding(.top, 28).padding(.bottom, 22)
                .frame(maxWidth: 776, alignment: .leading).frame(maxWidth: .infinity)
            }
            .onChange(of: finn.messages.last?.text) { _ in proxy.scrollTo("bottom", anchor: .bottom) }
            .onChange(of: finn.messages.last?.steps) { _ in proxy.scrollTo("bottom", anchor: .bottom) }
            .onChange(of: scrollTarget) { target in
                if let target { proxy.scrollTo(target, anchor: .center); scrollTarget = nil }
            }
            .onAppear { proxy.scrollTo("bottom", anchor: .bottom) }
        }
    }

    private var composerArea: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let error = finn.error { errorBanner(error) }
            if finn.busy || (!finn.connected && !finn.messages.isEmpty) {
                HStack(spacing: 8) {
                    if finn.busy { ProgressView().controlSize(.small) }
                    Text(finn.activity).font(.system(size: 12)).foregroundStyle(.secondary).lineLimit(2)
                    Spacer(minLength: 0)
                }.padding(.horizontal, 6).padding(.bottom, 2)
            }
            composer
            Text(finn.requestFootnote).font(.system(size: 10)).foregroundStyle(.secondary)
                .multilineTextAlignment(.center).frame(maxWidth: .infinity).padding(.horizontal, 8)
        }
        .frame(maxWidth: 720)
        .padding(.horizontal, 24)
        .frame(maxWidth: .infinity)
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 9) {
            if !finn.selectedPaths.isEmpty { selectedPathStrip.padding(.horizontal, 4) }
            ZStack(alignment: .topLeading) {
                if finn.prompt.isEmpty {
                    Text(finn.connected ? "Ask anything" : "Translate a play, or connect a model for chat")
                        .foregroundStyle(.secondary).padding(.horizontal, 5).padding(.top, 8)
                        .allowsHitTesting(false)
                }
                TextEditor(text: $finn.prompt)
                    .font(.system(size: 15)).frame(height: 56)
                    .scrollContentBackground(.hidden).focused($composerFocused)
                    .disabled(finn.busy).accessibilityLabel("Task")
            }
            HStack(spacing: 10) {
                Menu {
                    Button(action: finn.chooseFiles) { Label("Choose up to 8 files…", systemImage: "doc.on.doc") }
                    Button(action: finn.chooseFolder) { Label("Choose one folder…", systemImage: "folder") }
                } label: {
                    Image(systemName: "plus").font(.system(size: 20, weight: .regular)).frame(width: 30, height: 30)
                }
                .menuStyle(.borderlessButton).fixedSize()
                .disabled(finn.busy)
                .accessibilityLabel("Add local files or folder").help("Add exact local paths to this task")
                Button { finn.settingsPresented = true } label: {
                    HStack(spacing: 5) {
                        Text(finn.connected ? modelDisplayName : "Connect a model")
                            .font(.system(size: 11, weight: .medium)).lineLimit(1).truncationMode(.middle)
                        Image(systemName: "chevron.down").font(.system(size: 8, weight: .semibold))
                    }.foregroundStyle(.secondary)
                }.disabled(finn.busy).help(finn.providerSummary).accessibilityLabel("Model settings: \(finn.providerSummary)")
                Spacer(minLength: 8)
                if finn.busy {
                    Button(action: finn.cancel) {
                        Image(systemName: "stop.fill").font(.system(size: 11))
                            .frame(width: 32, height: 32).foregroundStyle(surface)
                            .background(foreground, in: Circle())
                    }
                    .keyboardShortcut(".", modifiers: .command).accessibilityLabel("Stop task").help("Stop task (⌘.)")
                } else {
                    Button(action: finn.submit) {
                        Image(systemName: "arrow.up").font(.system(size: 16, weight: .semibold))
                            .frame(width: 32, height: 32).foregroundStyle(surface)
                            .background(foreground.opacity(sendDisabled ? 0.25 : 1), in: Circle())
                    }
                    .keyboardShortcut(.return, modifiers: .command).disabled(sendDisabled)
                    .accessibilityLabel("Send task").help("Send task (⌘ Return)")
                }
            }
            .buttonStyle(FinnChromeButtonStyle())
        }
        .padding(14)
        .background(elevatedSurface, in: RoundedRectangle(cornerRadius: 22))
        .overlay(RoundedRectangle(cornerRadius: 22).strokeBorder(foreground.opacity(colorScheme == .dark ? 0.06 : 0.12)))
        .shadow(color: .black.opacity(colorScheme == .dark ? 0 : 0.04), radius: 8, y: 2)
    }

    private var modelDisplayName: String {
        finn.model.split(separator: "/").last.map(String.init) ?? finn.model
    }

    private func errorBanner(_ error: String) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: "exclamationmark.circle")
            Text(error).font(.system(size: 12)).textSelection(.enabled)
            Spacer(minLength: 6)
            Button { finn.error = nil } label: { Image(systemName: "xmark").font(.system(size: 11)) }
                .buttonStyle(.plain).accessibilityLabel("Dismiss error")
        }.foregroundStyle(.red).padding(12)
            .background(Color.red.opacity(0.06), in: RoundedRectangle(cornerRadius: 12))
    }

    private func starter(_ title: String, _ text: String, _ symbol: String) -> some View {
        Button { finn.prompt = text; composerFocused = true } label: {
            Label(title, systemImage: symbol).font(.system(size: 11))
                .foregroundStyle(.secondary).padding(.horizontal, 12).padding(.vertical, 9)
                .overlay(Capsule().strokeBorder(foreground.opacity(0.12)))
        }.buttonStyle(FinnChromeButtonStyle()).disabled(finn.busy)
    }

    private var conversationSearch: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("Search this conversation", text: $searchText).textFieldStyle(.plain)
                    .accessibilityLabel("Search this conversation")
                Button("Done") { searchPresented = false }.keyboardShortcut(.cancelAction)
            }.padding(12).background(editorSurface, in: RoundedRectangle(cornerRadius: 12))
            Text("Current conversation").font(.system(size: 12, weight: .medium)).foregroundStyle(.secondary)
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 8) {
                    ForEach(searchResults) { message in
                        Button {
                            pendingSearchTarget = message.id
                            searchPresented = false
                        } label: {
                            VStack(alignment: .leading, spacing: 5) {
                                Text(message.role == "user" ? "You" : "Finn").font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary)
                                Text(verbatim: message.text).font(.system(size: 13)).lineLimit(4)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }.padding(12).background(editorSurface.opacity(0.65), in: RoundedRectangle(cornerRadius: 10))
                        }.buttonStyle(FinnChromeButtonStyle())
                    }
                    if searchResults.isEmpty {
                        Text("No matching messages.").foregroundStyle(.secondary).frame(maxWidth: .infinity).padding(.top, 40)
                    }
                }
            }
        }.padding(24).frame(width: 540, height: 420).background(surface)
    }

    private func finishSearch() {
        guard let target = pendingSearchTarget else { return }
        pendingSearchTarget = nil
        scrollTarget = target
    }

    private var searchResults: [ChatMessage] {
        let query = searchText.trimmingCharacters(in: .whitespacesAndNewlines)
        return finn.messages.filter { !$0.text.isEmpty && (query.isEmpty || $0.text.localizedCaseInsensitiveContains(query)) }
    }
    private var selectedPathStrip: some View {
        VStack(alignment: .leading, spacing: 6) {
            let folderSelected = finn.selectedPaths.first?.kind == .folder
            Text(folderSelected ? "1 folder selected" : "\(finn.selectedPaths.count) of \(maxSelectedTaskFiles) files selected")
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
                .accessibilityLabel(folderSelected ? "One folder selected" : "\(finn.selectedPaths.count) files selected, maximum \(maxSelectedTaskFiles)")
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    ForEach(finn.selectedPaths) { selection in
                        HStack(spacing: 6) {
                            Image(systemName: selection.kind == .folder ? "folder.fill" : "doc.fill")
                                .foregroundStyle(accent)
                            Text(selection.name)
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .frame(maxWidth: 180)
                                .help(selection.path)
                                .accessibilityLabel("\(selection.kind.rawValue.capitalized): \(selection.path)")
                            Button { finn.removeSelectedPath(selection) } label: {
                                Image(systemName: "xmark.circle.fill")
                            }
                            .buttonStyle(.plain)
                            .disabled(finn.busy)
                            .accessibilityLabel("Remove \(selection.path)")
                            .help("Remove \(selection.name)")
                        }
                        .padding(.leading, 9)
                        .padding(.trailing, 7)
                        .padding(.vertical, 5)
                        .background(Color.secondary.opacity(0.10), in: Capsule())
                    }
                }
            }
            .frame(height: 30)

        }
    }
    @ViewBuilder private func messageView(_ message: ChatMessage) -> some View {
        if message.role == "user" {
            HStack {
                Spacer(minLength: 80)
                Text(verbatim: message.text)
                    .font(.system(size: 15)).lineSpacing(4).textSelection(.enabled)
                    .padding(.horizontal, 18).padding(.vertical, 12)
                    .background(editorSurface, in: RoundedRectangle(cornerRadius: 20))
            }
        } else {
            VStack(alignment: .leading, spacing: 12) {
                if message.text.isEmpty {
                    HStack(spacing: 9) {
                        if finn.busy { ProgressView().controlSize(.small) }
                        Text(finn.busy ? "Working on your request…" : "No response text.")
                            .font(.system(size: 14)).foregroundStyle(.secondary)
                    }
                } else {
                    Text(.init(message.text)).font(.system(size: 15)).lineSpacing(6)
                        .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }
                if !message.steps.isEmpty || message.receiptStatus != nil { taskActivityView(message) }
                if !message.summary.isEmpty {
                    Text(message.summary).font(.system(size: 11)).foregroundStyle(.secondary)
                }
                if !message.text.isEmpty {
                    Button {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(message.text, forType: .string)
                        copiedMessage = message.id
                    } label: {
                        Image(systemName: copiedMessage == message.id ? "checkmark" : "doc.on.doc")
                            .font(.system(size: 13)).foregroundStyle(.secondary).frame(width: 28, height: 26)
                    }
                    .buttonStyle(FinnChromeButtonStyle())
                    .help(copiedMessage == message.id ? "Copied" : "Copy response")
                    .accessibilityLabel(copiedMessage == message.id ? "Response copied" : "Copy response")
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

        }
    }

    private func taskActivityView(_ message: ChatMessage) -> some View {
        DisclosureGroup(isExpanded: Binding(
            get: { expandedRecords.contains(message.id) },
            set: { expanded in
                if expanded { expandedRecords.insert(message.id) }
                else { expandedRecords.remove(message.id) }
            }
        )) {
            VStack(alignment: .leading, spacing: 10) {
                if message.steps.isEmpty {
                    Text("No local tool actions were recorded.").font(.callout).foregroundStyle(.secondary)
                } else {
                    VStack(alignment: .leading, spacing: 9) {
                        ForEach(message.steps) { step in taskStepView(step) }
                    }
                }
                if message.receiptTruncated {
                    Label("Only the first \(maxVisibleTaskSteps) actions are shown.", systemImage: "ellipsis.circle")
                        .font(.caption).foregroundStyle(.secondary)
                }
                if message.receiptStatus != nil {
                    Text("Step states report tool execution. Review important outputs before relying on them.")
                        .font(.caption2).foregroundStyle(.secondary)
                }
            }.padding(.top, 10)
        } label: {
            HStack(spacing: 7) {
                Image(systemName: "list.bullet.clipboard").font(.system(size: 12))
                Text("\(message.steps.count) \(message.steps.count == 1 ? "action" : "actions")")
                    .font(.system(size: 12, weight: .medium))
                Spacer(minLength: 8)
                if let status = message.receiptStatus {
                    Text(status.displayName).font(.system(size: 11)).lineLimit(1)
                }
            }.foregroundStyle(.secondary)
        }
        .padding(12)
        .background(editorSurface.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))

    }

    private func taskStepView(_ step: VisibleTaskStep) -> some View {
        HStack(alignment: .top, spacing: 10) {
            stepStatusIcon(step.status)
                .frame(width: 17, height: 17)
                .padding(.top, 1)
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(step.title).font(.callout.weight(.medium))
                    Spacer(minLength: 8)
                    Text(step.status.displayName)
                        .font(.caption.weight(.medium))
                        .foregroundStyle(stepStatusColor(step.status))
                }
                if let artifact = step.artifact {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("\(step.artifactLabel ?? "Target"): \(artifact.name ?? URL(fileURLWithPath: artifact.path).lastPathComponent)")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        Text(verbatim: artifact.path)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                            .textSelection(.enabled)
                    }

                }
            }
        }

    }

    @ViewBuilder private func stepStatusIcon(_ status: VisibleTaskStepStatus) -> some View {
        if status == .running {
            ProgressView()
                .controlSize(.small)
                .accessibilityLabel("Running")
        } else {
            Image(systemName: stepStatusSymbol(status))
                .foregroundStyle(stepStatusColor(status))
                .accessibilityHidden(true)
        }
    }

    private func stepStatusSymbol(_ status: VisibleTaskStepStatus) -> String {
        switch status {
        case .running: return "circle"
        case .completed: return "checkmark.circle.fill"
        case .failed: return "xmark.octagon.fill"
        case .denied: return "hand.raised.fill"
        case .uncertain: return "questionmark.diamond.fill"
        case .cancelled: return "stop.circle.fill"
        }
    }

    private func stepStatusColor(_ status: VisibleTaskStepStatus) -> Color {
        switch status {
        case .running, .completed: return accent
        case .failed: return .red
        case .denied, .uncertain: return .orange
        case .cancelled: return .secondary
        }
    }


}

final class SettingsDraft: ObservableObject {
    @Published var provider = DesktopProvider.openrouter
    @Published var openRouterModel = defaultOpenRouterModel
    @Published var localModel = ""
    @Published var localBaseURL = defaultLocalBaseURL
    @Published var localVision = false
    @Published var reasoning = "medium"
    @Published var mailSender = ""
}

private struct OpenRouterModelBrowser: View {
    private struct Model: Decodable, Identifiable {
        let id: String
        let name: String
    }
    private struct Catalog: Decodable { let data: [Model] }

    @Binding var selection: String
    private final class BrowserState: ObservableObject {
        @Published var browsing = false
        @Published var query = ""
        @Published var models: [Model] = []
        @Published var failure: String?
        @Published var attempt = 0
    }
    @StateObject private var catalogState = BrowserState()

    private var matches: [Model] {
        let term = catalogState.query.trimmingCharacters(in: .whitespacesAndNewlines)
        return term.isEmpty ? catalogState.models : catalogState.models.filter {
            $0.id.localizedCaseInsensitiveContains(term) || $0.name.localizedCaseInsensitiveContains(term)
        }
    }

    var body: some View {
        Button("Browse OpenRouter models…") {
            catalogState.query = ""
            catalogState.browsing = true
        }
        .popover(isPresented: $catalogState.browsing) {
            VStack(alignment: .leading, spacing: 10) {
                TextField("Search by model or provider", text: $catalogState.query)
                    .textFieldStyle(.roundedBorder)
                if let failure = catalogState.failure {
                    Text(failure).foregroundStyle(.secondary)
                    Button("Try again") { catalogState.attempt += 1 }
                } else if catalogState.models.isEmpty {
                    ProgressView("Loading models…")
                } else if matches.isEmpty {
                    Text("No matching models").foregroundStyle(.secondary)
                } else {
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(matches) { model in
                                Button {
                                    selection = model.id
                                    catalogState.browsing = false
                                } label: {
                                    HStack {
                                        VStack(alignment: .leading) {
                                            Text(model.name)
                                            Text(model.id).font(.caption).foregroundStyle(.secondary)
                                        }
                                        Spacer()
                                        if selection == model.id { Image(systemName: "checkmark") }
                                    }.padding(6).contentShape(Rectangle())
                                }.buttonStyle(.plain)
                            }
                        }
                    }
                }
                Spacer(minLength: 0)
            }
            .padding().frame(width: 380, height: 330)
            .task(id: catalogState.attempt) {
                catalogState.failure = nil
                do {
                    let url = URL(string: "https://openrouter.ai/api/v1/models?output_modalities=all")!
                    let (data, response) = try await URLSession.shared.data(from: url)
                    guard (response as? HTTPURLResponse)?.statusCode == 200 else {
                        throw URLError(.badServerResponse)
                    }
                    let catalog = try JSONDecoder().decode(Catalog.self, from: data)
                    guard !catalog.data.isEmpty else { throw URLError(.zeroByteResource) }
                    try Task.checkCancellation()
                    catalogState.models = catalog.data.sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
                } catch {
                    if !Task.isCancelled { catalogState.failure = "Couldn’t load the OpenRouter catalog. " + error.localizedDescription }
                }
            }
        }
    }
}

struct SettingsView: View {
    @EnvironmentObject private var finn: FinnModel
    @Environment(\.dismiss) private var dismiss
    @StateObject private var draft = SettingsDraft()
    @FinnViewState<String?> private var kindlePermissionStatus = nil
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(finn.connected ? "Finn settings" : "Welcome to Finn").font(.title.weight(.semibold))
                Spacer()
                Button(finn.connected ? "Done" : "Not now") { dismiss() }.disabled(finn.checkingConnection)
            }.padding(.horizontal, 30).padding(.top, 28).padding(.bottom, 16)
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    Text("Choose where Finn runs its assistant model. The connection is tested before these settings are saved.")
                        .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    Picker("Model provider", selection: $draft.provider) {
                        ForEach(DesktopProvider.allCases) { provider in
                            Text(provider.displayName).tag(provider)
                        }
                    }
                    .pickerStyle(.segmented)
                    .accessibilityLabel("Model provider")

                    if draft.provider == .openrouter { openRouterSettings } else { localSettings }

                    VStack(alignment: .leading, spacing: 8) {
                        Text("Apple Mail sender").font(.headline)
                        TextField("office@example.com", text: $draft.mailSender)
                            .textFieldStyle(.roundedBorder)
                            .accessibilityLabel("Apple Mail sender address")
                        Text("Required only for sending email. Finn verifies that this exact address belongs to an enabled Apple Mail account and shows it in the final approval. Leave it empty to disable sending.")
                            .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    }.disabled(finn.checkingConnection)
                    Divider()
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Permissions & updates").font(.headline)
                        Text("macOS asks for access when a task needs protected folders or Apple Mail. Enable access only for the features you want to use. Finn never needs Full Disk Access for ordinary document tasks.")
                            .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                        Button("Check Kindle permissions") {
                            let capture = CGPreflightScreenCaptureAccess() ? "Allowed" : "Not granted"
                            let accessibility = AXIsProcessTrusted() ? "Allowed" : "Not granted"
                            kindlePermissionStatus = "Screen Recording: \(capture) · Accessibility: \(accessibility)"
                        }
                        if let kindlePermissionStatus {
                            Text(kindlePermissionStatus).font(.callout).textSelection(.enabled)
                        }
                        HStack {
                            Link("Download updates", destination: URL(string: "https://github.com/makisf4/finn-agent/releases")!)
                            Button("Help & privacy") {
                                if let url = Bundle.main.url(forResource: "Help", withExtension: "html") { NSWorkspace.shared.open(url) }
                            }.buttonStyle(.link)
                        }
                    }
                    if let error = finn.error {
                        Text(error).font(.callout).foregroundStyle(.red).textSelection(.enabled)
                            .accessibilityLabel("Connection error: \(error)")
                    }
                }.padding(.horizontal, 30).padding(.bottom, 20)
            }
            Divider()
            HStack {
                if draft.provider == .openrouter, finn.hasSavedKey {
                    Button("Forget OpenRouter key", role: .destructive, action: finn.forgetKey)
                        .disabled(finn.checkingConnection)
                }
                Spacer()
                if finn.checkingConnection { ProgressView().controlSize(.small) }
                Button(finn.checkingConnection ? "Testing connection…" : "Test & connect") {
                    finn.connect(
                        provider: draft.provider, openRouterModel: draft.openRouterModel,
                        localModel: draft.localModel, localBaseURL: draft.localBaseURL,
                        localVision: draft.localVision, reasoning: draft.reasoning,
                        mailSender: draft.mailSender
                    )
                }
                .buttonStyle(.borderedProminent).disabled(finn.checkingConnection)
            }.padding(.horizontal, 30).padding(.vertical, 18)
        }.frame(width: 620, height: 720).interactiveDismissDisabled(finn.checkingConnection)
            .onAppear {
                draft.provider = finn.provider
                draft.openRouterModel = finn.openRouterModel
                draft.localModel = finn.localModel
                draft.localBaseURL = finn.localBaseURL
                draft.localVision = finn.localVision
                draft.reasoning = finn.reasoning
                draft.mailSender = finn.mailSender
            }
    }

    private var openRouterSettings: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 8) {
                Text("OpenRouter API key").font(.headline)
                SecureField(finn.hasSavedKey ? "Saved in Keychain — enter a new key to replace it" : "Paste your API key", text: $finn.keyEntry)
                    .textFieldStyle(.roundedBorder).disabled(finn.checkingConnection)
                    .accessibilityLabel("OpenRouter API key")
                Link("Get an API key from OpenRouter", destination: URL(string: "https://openrouter.ai/settings/keys")!)
                Text("The key is stored in macOS Keychain. Model requests go to OpenRouter and its selected provider. Finn requires zero-data-retention routing and denies provider data collection on every request; the connection test fails rather than weakening that policy.")
                    .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            VStack(alignment: .leading, spacing: 8) {
                Text("Assistant model").font(.headline)
                TextField("provider/model", text: $draft.openRouterModel)
                    .textFieldStyle(.roundedBorder).accessibilityLabel("OpenRouter assistant model")
                OpenRouterModelBrowser(selection: $draft.openRouterModel)
                Picker("Reasoning", selection: $draft.reasoning) {
                    ForEach(supportedReasoningEfforts, id: \.self) { Text($0.capitalized).tag($0) }
                }.pickerStyle(.segmented)
                Text("The test checks the key, model, streaming, tool support, and strict privacy routing. It may use a small amount of your OpenRouter credits.")
                    .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
        }.disabled(finn.checkingConnection)
    }

    private var localSettings: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 8) {
                Text("Local OpenAI-compatible endpoint").font(.headline)
                TextField(defaultLocalBaseURL, text: $draft.localBaseURL)
                    .textFieldStyle(.roundedBorder).accessibilityLabel("Local model endpoint")
                HStack {
                    Button("Ollama") { draft.localBaseURL = "http://127.0.0.1:11434/v1" }
                    Button("LM Studio") { draft.localBaseURL = "http://127.0.0.1:1234/v1" }
                    Button("llama.cpp") { draft.localBaseURL = "http://127.0.0.1:8080/v1" }
                }.buttonStyle(.bordered)
                Text("For this version, Finn accepts only a server on this Mac: localhost, 127.x.x.x, or [::1]. No API key is sent.")
                    .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            VStack(alignment: .leading, spacing: 8) {
                Text("Loaded model ID").font(.headline)
                TextField("qwen3:8b", text: $draft.localModel)
                    .textFieldStyle(.roundedBorder).accessibilityLabel("Local model ID")
                Label("Required: chat, streaming, and function tools", systemImage: "checkmark.circle")
                    .font(.callout)
                    .accessibilityLabel("Required capabilities: chat, streaming, and function tools")
                Toggle("This model accepts image input", isOn: $draft.localVision)
                    .accessibilityHint("Enable only if this exact local model supports OpenAI-compatible image input")
                Text("Finn tests chat, streaming, and tool compatibility before connecting. Vision is an explicit declaration for the selected model. OpenRouter web tools and image generation are unavailable in local mode.")
                    .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Label("Model requests stay on the selected loopback endpoint. Finn cannot verify how that local server stores data.", systemImage: "lock.desktopcomputer")
                .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        }.disabled(finn.checkingConnection)
    }
}

final class FinnAppDelegate: NSObject, NSApplicationDelegate {
    var onTerminate: (() -> Void)?
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
    func applicationWillTerminate(_ notification: Notification) { onTerminate?() }
    func applicationDidFinishLaunching(_ notification: Notification) { NSApp.activate(ignoringOtherApps: true) }
}

#if !FINN_CORE_TESTS
@main struct FinnDesktopApp: App {
    @NSApplicationDelegateAdaptor(FinnAppDelegate.self) private var delegate
    @StateObject private var finn = FinnModel()
    var body: some Scene {
        WindowGroup("Finn") {
            ContentView().environmentObject(finn)
                .onAppear { delegate.onTerminate = { finn.shutdown() } }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1100, height: 760)
        .commands {
            CommandGroup(replacing: .newItem) {
                Button("New Conversation", action: finn.newConversation).keyboardShortcut("n")
                    .disabled(finn.busy || !finn.connected)
            }
            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { finn.settingsPresented = true }.keyboardShortcut(",")
                    .disabled(finn.busy)
            }
        }
    }
}
#endif
