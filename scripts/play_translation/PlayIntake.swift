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

// A short request may omit trailing parenthesized edition/series metadata.
func matchesTitle(_ candidate: String, _ requested: String) -> Bool {
    let value = candidate.split(whereSeparator: { $0.isWhitespace }).joined(separator: " ")
    let request = requested.split(whereSeparator: { $0.isWhitespace }).joined(separator: " ")
    guard !request.isEmpty else { return false }
    if same(value, request) { return true }
    let base = value.replacingOccurrences(of: #"(?: \([^()]+\))+$"#, with: "", options: .regularExpression)
    return same(base, request)
}

func titleInWindow(_ window: AXUIElement, _ title: String) -> Bool {
    let name = string(window, kAXTitleAttribute)
    let clean = name.replacingOccurrences(of: #"(?i)^Kindle [–—-] | [–—-] (?:Amazon )?Kindle$"#,
                                          with: "", options: .regularExpression)
    return matchesTitle(clean, title)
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
    guard let running = NSRunningApplication.runningApplications(withBundleIdentifier: kindleID).first else {
        throw IntakeError("Amazon Kindle has not launched.")
    }
    if !running.isActive {
        running.activate(options: [])
        for _ in 0..<32 where !running.isActive { Thread.sleep(forTimeInterval: 0.125) }
    }
    let app = try kindle(), w = try focused(app)
    if (try? reader(title)) != nil { return }
    if isNormal(scan(w)) { try togglePreview(app, w) }
    if titleInWindow(w, title) || (try? reader(title)) != nil { return }
    var nodes = scan(w)
    // Return to the Library only through a recognized Kindle control.
    if pressNamed(nodes, ["Go to library", "Library", "Your Library", "Close Book", "Βιβλιοθήκη"]) {
        Thread.sleep(forTimeInterval: 0.6)
        nodes = scan(try focused(app))
    }
    func openMatch(_ nodes: [AXUIElement]) throws -> Bool {
        var matches: [(AXUIElement, String)] = []
        var cardLabels = Set<[String]>()
        for item in nodes where role(item) == kAXButtonRole {
            let values = labels(item)
            for value in values {
                // Capture title up to Kindle's reading metadata, preserving commas in the title.
                var candidate = value.components(separatedBy: .newlines).first ?? value
                if let marker = candidate.range(of: #", (?:(?:\d+% read|unread)(?:,|$))"#,
                                                options: [.regularExpression, .caseInsensitive]) {
                    candidate = String(candidate[..<marker.lowerBound])
                } else if values.contains(where: { $0.localizedCaseInsensitiveContains("Reading is ") ||
                                                   $0.localizedCaseInsensitiveContains("Book Downloaded") }),
                          let separator = candidate.range(of: ", "),
                          matchesTitle(String(candidate[..<separator.lowerBound]), title) {
                    candidate = String(candidate[..<separator.lowerBound])
                }
                if matchesTitle(candidate, title) {
                    // Kindle can repeat the same card on multiple library shelves.
                    // Identical bare titles provide no edition identity.
                    let hasMetadata = values.contains { !same($0, candidate) }
                    if !hasMetadata || cardLabels.insert(values).inserted {
                        matches.append((item, candidate))
                    }
                    break
                }
            }
        }
        if matches.isEmpty {
            matches = nodes.compactMap { node in
                guard [kAXStaticTextRole, "AXHeading", "AXLink"].contains(role(node)),
                      let candidate = labels(node).first(where: { matchesTitle($0, title) }) else { return nil }
                return (node, candidate)
            }
        }
        guard matches.count <= 1 else {
            throw IntakeError("Several Kindle library entries match ‘\(title)’. Open the edition you want in Kindle and retry.")
        }
        for (item, candidate) in matches {
            var node = item
            for _ in 0..<4 {
                if press(node) {
                    var revealed = false
                    for _ in 0..<30 {
                        let opened = try focused(app)
                        if (try? reader(candidate)) != nil { return true }
                        if !revealed && isNormal(scan(opened)) {
                            try togglePreview(app, opened)
                            revealed = true
                        }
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
    throw IntakeError("Could not open a library match for ‘\(title)’. Open that edition in Kindle's reader, then retry.")
}

func identifier(_ node: AXUIElement) -> String { string(node, kAXIdentifierAttribute) }
func hasReaderToolbar(_ nodes: [AXUIElement]) -> Bool {
    nodes.contains { role($0) == kAXButtonRole && labels($0).contains("In-book Search") }
}
func isNormal(_ nodes: [AXUIElement]) -> Bool {
    !hasReaderToolbar(nodes) && nodes.contains { identifier($0) == "ReaderView" } &&
        !nodes.contains { ["PageLocationText", "toc_table_view", "rateAndReviewWidget-rating-label"].contains(identifier($0)) }
}
func isReview(_ nodes: [AXUIElement]) -> Bool {
    nodes.contains { identifier($0) == "rateAndReviewWidget-rating-label" }
}
func togglePreview(_ app: NSRunningApplication, _ window: AXUIElement) throws {
    var position = CGPoint.zero, size = CGSize.zero
    guard app.isActive, let pos = attr(window,kAXPositionAttribute), let sz = attr(window,kAXSizeAttribute),
          CFGetTypeID(pos) == AXValueGetTypeID(), CFGetTypeID(sz) == AXValueGetTypeID(),
          AXValueGetValue(unsafeBitCast(pos, to: AXValue.self), .cgPoint, &position),
          AXValueGetValue(unsafeBitCast(sz, to: AXValue.self), .cgSize, &size) else {
        throw IntakeError("Keep the Kindle reader focused to show its progress.")
    }
    let center = CGPoint(x: position.x + size.width / 2, y: position.y + size.height / 2)
    var hit: AXUIElement?, pid: pid_t = 0
    guard AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(center.x), Float(center.y), &hit) == .success,
          let hit, AXUIElementGetPid(hit, &pid) == .success, pid == app.processIdentifier else {
        throw IntakeError("Keep the Kindle reader unobstructed to show its progress.")
    }
    for type in [CGEventType.leftMouseDown, .leftMouseUp] {
        CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: center,
                mouseButton: .left)?.postToPid(app.processIdentifier)
    }
    Thread.sleep(forTimeInterval: 0.45)
}

func reader(_ title: String) throws -> (NSRunningApplication, AXUIElement, [AXUIElement]) {
    let app = try kindle(), w = try focused(app)
    let nodes = scan(w)
    let heading = nodes.contains { node in
        ["AXHeading", kAXStaticTextRole].contains(role(node)) && labels(node).contains { matchesTitle($0, title) }
    }
    let readerUI = nodes.contains { ["ReaderView", "PageLocationText", "BluePage"].contains(identifier($0)) ||
        labels($0).contains("In-book Search") }
    let contentsTitle = nodes.contains { identifier($0) == "toc_header_title" && labels($0).contains { matchesTitle($0, title) } }
    guard contentsTitle || titleInWindow(w, title) || (readerUI && (heading || (try? visibleTitleMatches(app, w, title)) == true)) else {
        throw IntakeError("Could not verify the Kindle reader title. Show the named book and retry.")
    }
    return (app, w, nodes)
}

func windowID(_ app: NSRunningApplication, _ window: AXUIElement) throws -> Int {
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
    guard readers.count == 1, let id = readers[0][kCGWindowNumber as String] as? Int else {
        throw IntakeError("No unique on-screen Kindle reader window matched. Check Screen Recording permission.")
    }
    return id
}

// Immersive Kindle windows can expose only “Kindle” to Accessibility while
// drawing the full book title in the page header. Inspect only that window's header.
func readerBand(_ app: NSRunningApplication, _ window: AXUIElement, footer: Bool = false) throws -> [[String: Any]] {
    let id = try windowID(app, window)
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                           attributes: [.posixPermissions: 0o700])
    defer { try? FileManager.default.removeItem(at: directory) }
    let shot = directory.appendingPathComponent("reader.png")
    let capture = Process()
    capture.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    capture.arguments = ["-x", "-o", "-l", String(id), shot.path]
    try capture.run()
    capture.waitUntilExit()
    guard capture.terminationStatus == 0, app.isActive, CFEqual(window, try focused(app)),
          let source = CGImageSourceCreateWithURL(shot as CFURL, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { return [] }
    let height = max(1, image.height / (footer ? 5 : 8))
    let strip = CGRect(x: 0, y: footer ? image.height - height : 0, width: image.width, height: height)
    guard let cropped = image.cropping(to: strip) else { return [] }
    return try recognize(cropped)
}

func visibleTitleMatches(_ app: NSRunningApplication, _ window: AXUIElement, _ title: String) throws -> Bool {
    return try readerBand(app, window).contains { row in
        guard let value = row["text"] as? String else { return false }
        // Vision occasionally reads the digit in an edition suffix as the letter O.
        return matchesTitle(value, title) || matchesTitle(value.replacingOccurrences(of: #"(?i)book O\)"#,
                             with: "Book 0)", options: .regularExpression), title)
    }
}

func current(_ title: String, _ bound: Int?) throws -> (NSRunningApplication, AXUIElement, [AXUIElement]) {
    let app = try kindle(), w = try focused(app)
    guard let bound, try windowID(app, w) == bound else { throw IntakeError("Kindle changed its reader window.") }
    let nodes = scan(w)
    if isReview(nodes) {
        guard nodes.contains(where: { identifier($0) == "titleWidget-title" && labels($0).contains { matchesTitle($0, title) } }) else {
            throw IntakeError("Could not confirm the requested title on the end-of-book sheet.")
        }
        return (app, w, nodes)
    }
    if isNormal(nodes) { return (app, w, nodes) }
    return try reader(title)
}

func leavePreview(_ app: NSRunningApplication, _ window: AXUIElement, _ nodes: [AXUIElement]) throws {
    if isNormal(nodes) { return }
    if let selected = nodes.first(where: { role($0) == "AXLink" && (identifier($0) == "BluePage" ||
        labels($0).contains { $0.localizedCaseInsensitiveContains("Current Location") }) }) {
        guard press(selected) else { throw IntakeError("Kindle could not select the current page.") }
    } else if hasReaderToolbar(nodes) && nodes.contains(where: {
        identifier($0) == "ReaderView" || labels($0).contains("Bird's Eye View")
    }) {
        try togglePreview(app, window)
    } else {
        throw IntakeError("Kindle could not return to the selected page from its preview.")
    }
    for _ in 0..<15 {
        Thread.sleep(forTimeInterval: 0.12)
        if app.isActive, CFEqual(window, try focused(app)), isNormal(scan(window)) { return }
    }
    throw IntakeError("Kindle did not return to its single-page reader.")
}

func preview(_ title: String, _ bound: Int?) throws -> (NSRunningApplication, AXUIElement, [AXUIElement]) {
    let (app, w, nodes) = try current(title, bound)
    if isNormal(nodes) {
        try togglePreview(app, w)
        for _ in 0..<12 {
            if let result = try? reader(title), !isNormal(result.2) { return result }
            Thread.sleep(forTimeInterval: 0.12)
        }
        throw IntakeError("The page preview did not confirm the requested title.")
    }
    return (app, w, nodes)
}

func captureState(_ title: String, _ bound: Int?) throws {
    let (_, _, nodes) = try current(title, bound)
    if isReview(nodes) {
        try json(["review": true]); return
    }
    guard isNormal(nodes) else { throw IntakeError("Kindle is displaying a preview instead of one reading page.") }
    // A changed accessible text prefix means the page moved during the screenshot.
    let prefix = nodes.filter { role($0) == "AXGenericElement" }.map { string($0,kAXValueAttribute) }.max { $0.count < $1.count } ?? ""
    try json(["window": bound!, "content": String(prefix.prefix(500)), "counters": [], "end": false])
}

func position(_ title: String, _ bound: Int?) throws {
    let (app, w, toolbar) = try preview(title, bound)
    let pattern = #"(?i)^(?:page|σελίδα|location|θέση)\s+[\d,]+\s*(?:of|από|/)\s*[\d,]+"#
    func counters(_ nodes: [AXUIElement]) -> [String] {
        let accessible = nodes.filter { ["AXStaticText", "AXHeading"].contains(role($0)) || identifier($0) == "PageLocationText" }
            .flatMap { labels($0) }.filter { $0.range(of: pattern, options: .regularExpression) != nil }
        if !accessible.isEmpty { return accessible }
        return ((try? readerBand(app, w, footer: true)) ?? []).compactMap { $0["text"] as? String }
            .filter { $0.range(of: pattern, options: .regularExpression) != nil }
    }
    var nodes = toolbar
    var found = counters(nodes)
    if found.isEmpty, pressNamed(toolbar, ["Bird's Eye View", "Bird’s Eye View"]) {
        for _ in 0..<15 {
            Thread.sleep(forTimeInterval: 0.15)
            guard app.isActive, CFEqual(w, try focused(app)) else { throw IntakeError("Kindle lost focus.") }
            nodes = scan(w)
            if nodes.contains(where: { ["BluePage", "PageLocationText"].contains(identifier($0)) }) { break }
        }
        found = counters(nodes)
    }
    try leavePreview(app, w, nodes)
    try json(found)
}

func beginning(_ title: String, _ bound: Int?) throws {
    let (app, w, nodes) = try preview(title, bound)
    guard nodes.contains(where: { identifier($0) == "toc_table_view" }) || pressNamed(nodes, ["Table of Contents", "Πίνακας περιεχομένων"]) else {
        throw IntakeError("Could not open the Kindle table of contents to select Cover.")
    }
    for _ in 0..<20 {
        Thread.sleep(forTimeInterval: 0.15)
        guard app.isActive, CFEqual(w, try focused(app)) else { throw IntakeError("Kindle lost focus.") }
        if let table = scan(w).first(where: { identifier($0) == "toc_table_view" }),
           pressNamed(scan(table), ["Cover", "Εξώφυλλο"]) {
            Thread.sleep(forTimeInterval: 0.5)
            var (_, _, opened) = try current(title, bound)
            if let close = opened.first(where: { identifier($0) == "toc_close_icon" }), press(close) {
                for _ in 0..<20 {
                    Thread.sleep(forTimeInterval: 0.15)
                    (_, _, opened) = try current(title, bound)
                    if !opened.contains(where: { identifier($0) == "toc_table_view" }) { break }
                }
            }
            try leavePreview(app, w, opened)
            try json(["cover": true]); return
        }
    }
    throw IntakeError("This edition has no accessible Cover entry. Its beginning could not be verified.")
}

do {
    let args = Array(CommandLine.arguments.dropFirst())
    guard (2...3).contains(args.count) else { throw IntakeError("Expected operation and input.") }
    let bound = args.count == 3 ? Int(args[2]) : nil
    if args[0].hasPrefix("kindle-") && args[0] != "kindle-open" &&
        NSWorkspace.shared.frontmostApplication?.bundleIdentifier != kindleID {
        throw IntakeError("KINDLE_PAUSED: Bring the Kindle reader to the front to resume.")
    }
    switch args[0] {
    case "pdf": try pdf(args[1])
    case "ocr":
        guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath:args[1]) as CFURL, nil),
              let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { throw IntakeError("Could not read screenshot.") }
        try json(try recognize(image))
    case "kindle-open":
        try openTitle(args[1])
        let (app, w, _) = try reader(args[1])
        try json(["window": try windowID(app, w)])
    case "kindle-state": try captureState(args[1], bound)
    case "kindle-position": try position(args[1], bound)
    case "kindle-begin": try beginning(args[1], bound)
    case "kindle-previous", "kindle-next":
        let (app, w, nodes) = try current(args[1], bound)
        try leavePreview(app, w, nodes)
        try key(args[0] == "kindle-next" ? 124 : 123, app: app)
    default: throw IntakeError("Unknown intake operation.")
    }
} catch {
    FileHandle.standardError.write(Data((error.localizedDescription + "\n").utf8))
    exit(1)
}
