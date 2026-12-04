// Local PDF rendering, OCR and interaction with the Kindle reader on macOS.
import Foundation
import AppKit
import PDFKit
import Vision
import ApplicationServices

struct IntakeError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

func json(_ value: Any) throws {
    let data = try JSONSerialization.data(withJSONObject: value)
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data([10]))
}

func recognize(_ image: CGImage) throws -> [[String: Any]] {
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = true
    if #available(macOS 13, *) { request.automaticallyDetectsLanguage = true }
    try VNImageRequestHandler(cgImage: image).perform([request])
    return (request.results ?? []).compactMap { observation in
        guard let candidate = observation.topCandidates(1).first else { return nil }
        return ["text": candidate.string, "confidence": candidate.confidence,
                "top": 1 - observation.boundingBox.maxY, "left": observation.boundingBox.minX]
    }
}

func blankPage(_ image: CGImage) -> Bool {
    // Downsample onto a white background; even a short line leaves dark pixels.
    let width = 300, height = 400
    var buffer = [UInt8](repeating: 255, count: width * height)
    return buffer.withUnsafeMutableBytes { raw in
        guard let context = CGContext(data: raw.baseAddress, width: width, height: height,
            bitsPerComponent: 8, bytesPerRow: width, space: CGColorSpaceCreateDeviceGray(),
            bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return false }
        context.interpolationQuality = .high
        context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        return !raw.contains { $0 < 238 }
    }
}

func pdf(_ path: String) throws {
    guard let book = PDFDocument(url: URL(fileURLWithPath: path)), !book.isLocked,
          (1...2000).contains(book.pageCount) else {
        throw IntakeError("The PDF could not be opened or is locked or exceeds 2,000 pages.")
    }
    guard book.allowsCopying else { throw IntakeError("This PDF does not allow text extraction.") }
    for i in 0..<book.pageCount {
        try autoreleasepool {
            guard let page = book.page(at: i) else { throw IntakeError("Missing PDF page \(i+1).") }
            var text = (page.string ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            var method = "text"
            let nativeLength = text.filter { !$0.isWhitespace }.count
            // Image-backed pages can have a searchable folio over a scanned body.
            if nativeLength < 100 || text.contains("�") {
                let bounds = page.bounds(for: .cropBox)
                guard bounds.width.isFinite, bounds.height.isFinite, bounds.width > 0, bounds.height > 0 else {
                    throw IntakeError("Invalid bounds on PDF page \(i+1).")
                }
                let scale = 2400 / max(bounds.width, bounds.height)
                let thumbnail = page.thumbnail(of: NSSize(width: bounds.width * scale, height: bounds.height * scale), for: .cropBox)
                guard let image = thumbnail.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
                    throw IntakeError("Could not render PDF page \(i+1).")
                }
                let lines = try recognize(image)
                let ocr = lines.compactMap { $0["text"] as? String }.joined(separator: "\n")
                if !ocr.isEmpty && (text.contains("�") || ocr.filter({ !$0.isWhitespace }).count > nativeLength + 3 || text.isEmpty) {
                    method = "ocr"; text = ocr
                }
                if text.isEmpty {
                    guard blankPage(image) else { throw IntakeError("PDF page \(i+1) contains an image but OCR found no readable text. Review this page before continuing.") }
                    method = "blank"
                }
            }
            try json(["page": i + 1, "total": book.pageCount, "method": method, "text": text])
        }
    }
}

let kindleID = "com.amazon.Lassen"
func kindle() throws -> NSRunningApplication {
    guard let app = NSRunningApplication.runningApplications(withBundleIdentifier: kindleID).first,
          app.isActive else { throw IntakeError("Amazon Kindle must be the frontmost application. Capture stopped.") }
    guard AXIsProcessTrusted() else { throw IntakeError("Allow Accessibility access for Finn in macOS System Settings, then retry.") }
    return app
}

func attr(_ element: AXUIElement, _ key: String) -> CFTypeRef? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, key as CFString, &value) == .success else { return nil }
    return value
}
func string(_ element: AXUIElement, _ key: String) -> String {
    attr(element, key) as? String ?? ""
}
func labels(_ element: AXUIElement) -> [String] {
    [kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute].map { string(element, $0) }.filter { !$0.isEmpty }
}
func role(_ e: AXUIElement) -> String { string(e, kAXRoleAttribute) }
func scan(_ root: AXUIElement) -> [AXUIElement] {
    var nodes = [root]
    var i = 0
    while i < nodes.count && i < 2500 {
        if let children = attr(nodes[i], kAXChildrenAttribute) as? [AXUIElement] {
            nodes.append(contentsOf: children.prefix(max(0, 2500 - nodes.count)))
        }
        i += 1
    }
    return nodes
}
func focused(_ app: NSRunningApplication) throws -> AXUIElement {
    let ax = AXUIElementCreateApplication(app.processIdentifier)
    AXUIElementSetMessagingTimeout(ax, 2)
    guard let w = attr(ax, kAXFocusedWindowAttribute), CFGetTypeID(w) == AXUIElementGetTypeID() else {
        throw IntakeError("Kindle has no focused reader window.")
    }
    return unsafeBitCast(w, to: AXUIElement.self)
}
func same(_ a: String, _ b: String) -> Bool {
    a.trimmingCharacters(in: .whitespacesAndNewlines).compare(b.trimmingCharacters(in: .whitespacesAndNewlines),
        options: [.caseInsensitive, .widthInsensitive]) == .orderedSame
}

func titleInWindow(_ window: AXUIElement, _ title: String) -> Bool {
    let name = string(window, kAXTitleAttribute)
    return [title, "\(title) – Kindle", "\(title) - Kindle", "Kindle — \(title)", "\(title) — Kindle",
            "\(title) - Amazon Kindle"].contains { same(name, $0) }
}

func press(_ element: AXUIElement) -> Bool {
    guard (attr(element, kAXEnabledAttribute) as? Bool) != false else { return false }
    return AXUIElementPerformAction(element, kAXPressAction as CFString) == .success ||
           AXUIElementPerformAction(element, "AXOpen" as CFString) == .success
}

func pressNamed(_ nodes: [AXUIElement], _ names: [String]) -> Bool {
    for node in nodes where labels(node).contains(where: { value in names.contains { same(value, $0) } }) {
        if press(node) { return true }
    }
    return false
}

func key(_ code: CGKeyCode, app: NSRunningApplication, flags: CGEventFlags = []) throws {
    guard app.isActive else { throw IntakeError("Kindle lost focus. Capture stopped.") }
    for down in [true, false] {
        guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else {
            throw IntakeError("Could not send Kindle a page navigation key.")
        }
        event.flags = flags
        event.postToPid(app.processIdentifier)
    }
}

func openTitle(_ title: String) throws {
    let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true]
    guard AXIsProcessTrustedWithOptions(options as CFDictionary) else {
        throw IntakeError("Grant the requested Accessibility permission in macOS System Settings, then retry Kindle capture.")
    }
    guard CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() else {
        throw IntakeError("Grant Screen Recording permission in macOS System Settings, then retry Kindle capture.")
    }
    let app = try kindle(), w = try focused(app)
    if titleInWindow(w, title) || (try? reader(title)) != nil { return }
    var nodes = scan(w)
    // Return to the Library only through a recognized Kindle control.
    if pressNamed(nodes, ["Go to library", "Library", "Your Library", "Βιβλιοθήκη"]) {
        Thread.sleep(forTimeInterval: 0.6)
        nodes = scan(try focused(app))
    }
    func openMatch(_ nodes: [AXUIElement]) throws -> Bool {
        let exact = nodes.filter { role($0) != kAXTextFieldRole && labels($0).contains { same($0, title) } }
        // Kindle's Mac library cards append author and reading metadata to the title.
        let cards = nodes.filter { item in
            guard role(item) == kAXButtonRole else { return false }
            let values = labels(item)
            return values.contains { value in
                guard let separator = value.range(of: title + ", ", options: [.anchored, .caseInsensitive, .widthInsensitive]) else { return false }
                let suffix = String(value[separator.upperBound...])
                return suffix.range(of: #"^\d+% read,"#, options: .regularExpression) != nil ||
                    values.contains { $0.localizedCaseInsensitiveContains("Reading is ") ||
                                      $0.localizedCaseInsensitiveContains("Book Downloaded") }
            }
        }
        for item in exact + cards {
            var node = item
            for _ in 0..<4 {
                if press(node) {
                    for _ in 0..<30 {
                        if (try? reader(title)) != nil { return true }
                        Thread.sleep(forTimeInterval: 0.25)
                    }
                    throw IntakeError("Kindle opened an item but the reader did not confirm the requested title.")
                }
                guard let parent = attr(node, kAXParentAttribute), CFGetTypeID(parent) == AXUIElementGetTypeID() else { break }
                node = unsafeBitCast(parent, to: AXUIElement.self)
                if role(node) == kAXWindowRole { break }
            }
        }
        return false
    }
    if try openMatch(nodes) { return }
    if let search = nodes.first(where: { role($0) == kAXTextFieldRole &&
        (string($0,kAXSubroleAttribute) == "AXSearchField" || labels($0).contains { $0.localizedCaseInsensitiveContains("search") }) }) {
        AXUIElementSetAttributeValue(search, kAXFocusedAttribute as CFString, kCFBooleanTrue)
        guard AXUIElementSetAttributeValue(search, kAXValueAttribute as CFString, title as CFString) == .success else {
            throw IntakeError("Kindle's library search field could not be filled.")
        }
        try key(36, app: app)
        for _ in 0..<10 {
            Thread.sleep(forTimeInterval: 0.3)
            if try openMatch(scan(try focused(app))) { return }
        }
    }
    throw IntakeError("Could not open an exact library match for ‘\(title)’. Open that edition in Kindle's reader, then retry.")
}

func reader(_ title: String) throws -> (NSRunningApplication, AXUIElement, [AXUIElement]) {
    let app = try kindle(), w = try focused(app)
    var nodes = scan(w)
    func hasButton(_ names: [String]) -> Bool {
        nodes.contains { role($0) == kAXButtonRole && labels($0).contains { label in names.contains { same(label, $0) } } }
    }
    // The Mac reader hides the title when the pointer leaves its toolbar.
    if !nodes.contains(where: { role($0) == "AXHeading" }) &&
        hasButton(["Add Bookmark", "Previous Page", "Next Page"]) {
        var origin = CGPoint.zero, size = CGSize.zero
        if let position = attr(w, kAXPositionAttribute), let bounds = attr(w, kAXSizeAttribute),
           CFGetTypeID(position) == AXValueGetTypeID(), CFGetTypeID(bounds) == AXValueGetTypeID(),
           AXValueGetValue(unsafeBitCast(position, to: AXValue.self), .cgPoint, &origin),
           AXValueGetValue(unsafeBitCast(bounds, to: AXValue.self), .cgSize, &size) {
            let toolbar = CGPoint(x: origin.x + size.width / 2, y: origin.y + min(60, size.height / 8))
            CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: toolbar,
                    mouseButton: .left)?.postToPid(app.processIdentifier)
            Thread.sleep(forTimeInterval: 0.35)
            nodes = scan(try focused(app))
        }
    }
    let progress = nodes.contains { labels($0).contains { $0.range(of: #"(?i)(page|σελίδα|location|θέση)\s+\d[\d,]*\s*(of|από|/)\s*\d[\d,]*"#, options: .regularExpression) != nil } }
    let heading = nodes.contains { node in
        ["AXHeading", kAXStaticTextRole].contains(role(node)) && labels(node).contains { same($0, title) }
    }
    guard titleInWindow(w, title) || (heading && (progress || hasButton(["In-book Search", "Close Book"]))) else {
        throw IntakeError("Could not verify the reader is displaying ‘\(title)’. Show the book title and its page or location counter in a single-page Kindle reader.")
    }
    return (app, w, nodes)
}

func captureState(_ title: String) throws {
    let (app, window, nodes) = try reader(title)
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String:Any]] ?? []
    var position = CGPoint.zero, size = CGSize.zero
    guard let pos = attr(window,kAXPositionAttribute), let sz = attr(window,kAXSizeAttribute),
          CFGetTypeID(pos) == AXValueGetTypeID(), CFGetTypeID(sz) == AXValueGetTypeID(),
          AXValueGetValue(unsafeBitCast(pos, to: AXValue.self), .cgPoint, &position),
          AXValueGetValue(unsafeBitCast(sz, to: AXValue.self), .cgSize, &size) else {
        throw IntakeError("Could not identify the bounds of the Kindle reader.")
    }
    let readers = windows.filter { row in
        guard row[kCGWindowOwnerPID as String] as? Int32 == app.processIdentifier,
              row[kCGWindowLayer as String] as? Int == 0,
              let bounds = row[kCGWindowBounds as String] as? [String:NSNumber] else { return false }
        let expected = ["X": position.x, "Y": position.y, "Width": size.width, "Height": size.height]
        return expected.allSatisfy { key,value in bounds[key].map { abs($0.doubleValue - value) < 3 } ?? false }
    }
    guard readers.count == 1, let id = readers[0][kCGWindowNumber as String] else {
        throw IntakeError("No unique on-screen Kindle reader window matched. Check Screen Recording permission.")
    }
    var counters = Set<String>(), atEnd = false
    func readControls(_ nodes: [AXUIElement]) {
        for node in nodes {
            for label in labels(node) where label.count < 150 {
                if label.range(of: #"(?i)^\s*(page|σελίδα|location|θέση)\s+\d[\d,]*\s*(of|από|/)\s*\d[\d,]*"#, options: .regularExpression) != nil { counters.insert(label) }
                if ["Next Page", "Επόμενη σελίδα"].contains(where: { same(label, $0) }) && (attr(node, kAXEnabledAttribute) as? Bool) == false { atEnd = true }
            }
        }
    }
    readControls(nodes)
    // A fresh launch may leave the reader in immersive mode. A single tap
    // in the centre reveals Kindle's progress footer without turning a page.
    if counters.isEmpty && nodes.contains(where: { role($0) == kAXButtonRole && labels($0).contains("Add Bookmark") }) {
        guard app.isActive else { throw IntakeError("Kindle lost focus before showing reading progress.") }
        let center = CGPoint(x: position.x + size.width / 2, y: position.y + size.height / 2)
        var hit: AXUIElement?
        var pid: pid_t = 0
        guard AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(center.x), Float(center.y), &hit) == .success,
              let hit, AXUIElementGetPid(hit, &pid) == .success, pid == app.processIdentifier else {
            throw IntakeError("Keep the Kindle reader unobstructed to show its progress footer.")
        }
        for type in [CGEventType.leftMouseDown, .leftMouseUp] {
            CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: center,
                    mouseButton: .left)?.post(tap: .cghidEventTap)
        }
        Thread.sleep(forTimeInterval: 0.6)
        let (_, updatedWindow, updatedNodes) = try reader(title)
        guard CFEqual(window, updatedWindow) else { throw IntakeError("Kindle changed its reader window.") }
        readControls(updatedNodes)
    }
    try json(["window": id, "counters": counters.sorted(), "end": atEnd])
}

do {
    let args = Array(CommandLine.arguments.dropFirst())
    guard args.count == 2 else { throw IntakeError("Expected operation and input.") }
    switch args[0] {
    case "pdf": try pdf(args[1])
    case "ocr":
        guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath:args[1]) as CFURL, nil),
              let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { throw IntakeError("Could not read screenshot.") }
        try json(try recognize(image))
    case "kindle-open": try openTitle(args[1])
    case "kindle-state": try captureState(args[1])
    case "kindle-begin":
        let (app, _, nodes) = try reader(args[1])
        if !pressNamed(nodes, ["Go to Beginning", "Beginning", "Cover", "Εξώφυλλο"]) {
            try key(115, app: app) // Home
        }
    case "kindle-previous":
        let (app, _, nodes) = try reader(args[1])
        if !pressNamed(nodes, ["Previous Page", "Προηγούμενη σελίδα"]) { try key(123, app: app) }
    case "kindle-next":
        let (app, _, nodes) = try reader(args[1])
        if !pressNamed(nodes, ["Next Page", "Επόμενη σελίδα"]) { try key(124, app: app) }
    default: throw IntakeError("Unknown intake operation.")
    }
} catch {
    FileHandle.standardError.write(Data((error.localizedDescription + "\n").utf8))
    exit(1)
}
