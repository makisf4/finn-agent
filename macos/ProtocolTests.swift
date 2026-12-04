import Foundation

@main struct ProtocolTests {
    @MainActor static func main() async throws {
        let decoder = EngineFrameDecoder()
        let frame = Data("FINN_EVENT {\"event\":\"delta\",\"task_id\":\"task-1\",\"text\":\"Παράδοση\\nnext\"}\n".utf8)
        // Deliberately split at every byte, including multibyte UTF-8 characters.
        var received: [[String: Any]] = []
        for byte in frame { received += decoder.receive(Data([byte])).events }
        precondition(received.count == 1)
        precondition(received[0]["text"] as? String == "Παράδοση\nnext")
        let batch = Data("ignored console line\nFINN_EVENT {\"event\":\"ready\",\"protocol\":6,\"version\":\"test\",\"assistant_models\":[\"provider/model\"],\"providers\":[\"openrouter\",\"local\"]}\nFINN_EVENT {\"event\":\"configuration_checking\",\"provider\":\"openrouter\"}\nFINN_EVENT {\"event\":\"configured\",\"provider\":\"openrouter\",\"model\":\"provider/model\",\"reasoning\":\"medium\",\"privacy\":\"strict\",\"tools\":true,\"vision\":\"declared\"}\n".utf8)
        let events = decoder.receive(batch).events
        precondition(events.count == 3)
        precondition(events[0]["event"] as? String == "ready")
        precondition(events[1]["event"] as? String == "configuration_checking")
        precondition(events[2]["event"] as? String == "configured")
        // Version negotiation belongs to FinnModel so the user receives the
        // explicit incompatible-version error instead of a malformed-frame error.
        let oldReadyDecoder = EngineFrameDecoder()
        let oldReady = oldReadyDecoder.receive(Data("FINN_EVENT {\"event\":\"ready\",\"protocol\":5,\"version\":\"old\",\"assistant_models\":[\"provider/model\"],\"providers\":[\"openrouter\",\"local\"]}\n".utf8))
        precondition(oldReady.events.count == 1 && oldReady.fatalError == nil)
        let missingProvidersDecoder = EngineFrameDecoder()
        let missingProviders = missingProvidersDecoder.receive(Data("FINN_EVENT {\"event\":\"ready\",\"protocol\":6,\"version\":\"test\",\"assistant_models\":[\"provider/model\"]}\n".utf8))
        precondition(missingProviders.events.isEmpty)
        precondition(missingProviders.fatalError == "Finn's engine sent an invalid desktop protocol event.")
        let leakingCheckDecoder = EngineFrameDecoder()
        let leakingCheck = leakingCheckDecoder.receive(Data("FINN_EVENT {\"event\":\"configuration_checking\",\"provider\":\"local\",\"base_url\":\"http://127.0.0.1:11434/v1\"}\n".utf8))
        precondition(leakingCheck.events.isEmpty)
        precondition(leakingCheck.fatalError == "Finn's engine sent an invalid desktop protocol event.")

        let localConfigurationDecoder = EngineFrameDecoder()
        let localConfiguration = localConfigurationDecoder.receive(Data("FINN_EVENT {\"event\":\"configured\",\"provider\":\"local\",\"model\":\"qwen3:8b\",\"reasoning\":\"not_requested\",\"privacy\":\"local_loopback\",\"tools\":true,\"vision\":\"not_declared\"}\n".utf8))
        precondition(localConfiguration.events.count == 1 && localConfiguration.fatalError == nil)
        let unsafeConfigurationDecoder = EngineFrameDecoder()
        let unsafeConfiguration = unsafeConfigurationDecoder.receive(Data("FINN_EVENT {\"event\":\"configured\",\"provider\":\"local\",\"model\":\"qwen3:8b\",\"reasoning\":\"not_requested\",\"privacy\":\"strict\",\"tools\":true,\"vision\":\"not_declared\"}\n".utf8))
        precondition(unsafeConfiguration.events.isEmpty)
        precondition(unsafeConfiguration.fatalError == "Finn's engine sent an invalid desktop protocol event.")

        let openRouterPending = PendingProviderConfiguration(
            provider: .openrouter, model: "provider/model", reasoning: "medium", baseURL: "",
            vision: true, key: "public-test-key", mailSender: ""
        )
        precondition(Set(openRouterPending.command.keys) == ["command", "provider", "api_key", "model", "reasoning"])
        precondition(openRouterPending.command["api_key"] as? String == "public-test-key")
        precondition(finnConfigurationMatches(events[2], expected: openRouterPending))
        let localPending = PendingProviderConfiguration(
            provider: .local, model: "qwen3:8b", reasoning: "high",
            baseURL: "http://127.0.0.1:11434/v1", vision: false,
            key: "must-not-leave-the-app", mailSender: ""
        )
        precondition(Set(localPending.command.keys) == ["command", "provider", "base_url", "model", "vision"])
        precondition(localPending.command["api_key"] == nil)
        precondition(finnConfigurationMatches(localConfiguration.events[0], expected: localPending))
        var wrongLocalConfirmation = localConfiguration.events[0]
        wrongLocalConfirmation["vision"] = "declared"
        precondition(finnConfigurationMatches(wrongLocalConfirmation, expected: localPending) == false)

        // A model switch can branch one chat, but only after explicit consent.
        let transcript = [ChatMessage(role: "user", text: "Question"), ChatMessage(role: "assistant", text: "Reply")]
        let interruptedChatID = UUID()
        var partial = ChatMessage(role: "assistant", text: "Unfinished stream")
        partial.steps = [
            VisibleTaskStep(index: 1, kind: .write, title: "First file", status: .completed, artifact: nil),
            VisibleTaskStep(index: 2, kind: .write, title: "Second file", status: .running, artifact: nil),
        ]
        let interruption = SavedChat(id: interruptedChatID, updated: Date(), messages: transcript + [partial],
                                     pendingAnswerID: partial.id)
        let interruptedDirectory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: interruptedDirectory) }
        try interruption.write(in: interruptedDirectory)
        let recovered = try SavedChat.load(from: interruptedDirectory)[0]
        precondition(recovered.id == interruptedChatID && recovered.pendingAnswerID == partial.id)
        precondition(recovered.reopenedMessages.last?.receiptStatus == .failed)
        precondition(recovered.reopenedMessages.last?.steps.map(\.status) == [.completed, .uncertain])
        precondition(recovered.reopenedMessages.last?.text != partial.text)
        precondition(recovered.reopenedMessages[1].text == "Reply")
        let original = SavedChat(id: UUID(), updated: Date(), messages: transcript)
        let model = "other/model"
        for choice in [ModelSwitchChoice.newChat, .continueCopy, .cancel] {
            var asked = false
            let selected = ModelSwitchChoice.forConfiguration(
                currentProvider: .openrouter, currentModel: "provider/model", nextProvider: .openrouter,
                nextModel: model, hasMessages: true
            ) { destination in
                precondition(destination == model)
                asked = true
                return choice
            }
            precondition(asked && selected == choice)
            let next = selected.nextChat(from: original.messages, model: model)
            switch choice {
            case .cancel: precondition(next == nil)
            case .newChat: precondition(next?.messages.isEmpty == true && next?.id != original.id)
            case .continueCopy:
                precondition(next?.id != original.id && next?.messages.map(\.id) == transcript.map(\.id))
                precondition(next?.title == "other/model · Question")
                precondition(original.title == "Question")
                let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
                defer { try? FileManager.default.removeItem(at: directory) }
                try original.write(in: directory)
                let copy = next!
                let followup = SavedChat(id: copy.id, updated: Date(),
                                         messages: copy.messages + [ChatMessage(role: "user", text: "Next")],
                                         continuationModel: copy.continuationModel)
                try followup.write(in: directory)
                let saved = try SavedChat.load(from: directory)
                precondition(saved.count == 2)
                precondition(saved.first { $0.id == original.id }?.messages.count == 2)
                precondition(saved.first { $0.id == copy.id }?.messages.last?.text == "Next")
            }
        }
        for (provider, destination, hasMessages) in [(DesktopProvider.local, model, true),
                                                     (.openrouter, "provider/model", true),
                                                     (.openrouter, model, false)] {
            let selected = ModelSwitchChoice.forConfiguration(
                currentProvider: .openrouter, currentModel: "provider/model", nextProvider: provider,
                nextModel: destination, hasMessages: hasMessages
            ) { _ in preconditionFailure("Unexpected history prompt") }
            precondition(selected == .newChat)
        }

        let stepFrame = Data("FINN_EVENT {\"event\":\"step\",\"task_id\":\"task-1\",\"index\":1,\"kind\":\"write\",\"title\":\"Create document\",\"status\":\"completed\",\"artifact\":{\"effect\":\"created_or_changed\",\"path\":\"/Users/test/Report.docx\",\"name\":\"Report.docx\"}}\n".utf8)
        precondition(decoder.receive(stepFrame).events.count == 1)
        let receiptFrame = Data("FINN_EVENT {\"event\":\"receipt\",\"task_id\":\"task-1\",\"status\":\"completed\",\"steps\":[{\"index\":1,\"kind\":\"write\",\"title\":\"Create document\",\"status\":\"completed\",\"artifact\":{\"effect\":\"created_or_changed\",\"path\":\"/Users/test/Report.docx\",\"name\":\"Report.docx\"}}],\"truncated\":false}\n".utf8)
        precondition(decoder.receive(receiptFrame).events.count == 1)

        let publicStep: [String: Any] = [
            "event": "step", "task_id": "task-1", "index": 1, "kind": "read",
            "title": "Read document", "status": "running",
        ]
        precondition(visibleTaskStep(from: publicStep, envelope: true)?.status == .running)
        var leakingStep = publicStep
        leakingStep["arguments"] = ["path": "/private/input.txt"]
        precondition(visibleTaskStep(from: leakingStep, envelope: true) == nil)
        var oversizedTitle = publicStep
        oversizedTitle["title"] = String(repeating: "é", count: 81)
        precondition(visibleTaskStep(from: oversizedTitle, envelope: true) == nil)
        var invalidStatus = publicStep
        invalidStatus["status"] = "success"
        precondition(visibleTaskStep(from: invalidStatus, envelope: true) == nil)

        let legacyDecoder = EngineFrameDecoder()
        let legacy = legacyDecoder.receive(Data("FINN_EVENT {\"event\":\"tool\",\"task_id\":\"task-1\",\"name\":\"write_file\",\"status\":\"complete\"}\n".utf8))
        precondition(legacy.events.isEmpty)
        precondition(legacy.fatalError == "Finn's engine sent an invalid desktop protocol event.")

        let rawReceipt: [String: Any] = [
            "event": "receipt", "task_id": "task-1", "status": "cancelled",
            "steps": [["index": 1, "kind": "write", "title": "Create document", "status": "uncertain"]],
            "truncated": false,
        ]
        let parsedReceipt = visibleTaskReceipt(from: rawReceipt)
        precondition(parsedReceipt?.0 == .cancelled)
        precondition(parsedReceipt?.1.first?.status == .uncertain)
        var runningReceipt = rawReceipt
        runningReceipt["steps"] = [["index": 1, "kind": "read", "title": "Read document", "status": "running"]]
        precondition(visibleTaskReceipt(from: runningReceipt) == nil)
        var unorderedReceipt = rawReceipt
        unorderedReceipt["steps"] = [["index": 2, "kind": "write", "title": "Create document", "status": "uncertain"]]
        precondition(visibleTaskReceipt(from: unorderedReceipt) == nil)
        var falselyTruncatedReceipt = rawReceipt
        falselyTruncatedReceipt["truncated"] = true
        precondition(visibleTaskReceipt(from: falselyTruncatedReceipt) == nil)

        let oversizedDecoder = EngineFrameDecoder(maxFrameBytes: 64)
        let oversized = oversizedDecoder.receive(Data(repeating: 65, count: 65))
        precondition(oversized.events.isEmpty)
        precondition(oversized.fatalError == "Finn's engine sent an oversized desktop protocol frame.")
        // A fatal protocol error stays latched until a new engine connection creates a new decoder.
        let afterOverflow = oversizedDecoder.receive(Data("FINN_EVENT {\"event\":\"reset\"}\n".utf8))
        precondition(afterOverflow.events.isEmpty && afterOverflow.fatalError == nil)

        let exactBoundDecoder = EngineFrameDecoder(maxFrameBytes: 64)
        precondition(exactBoundDecoder.receive(Data(repeating: 65, count: 64)).fatalError == nil)
        precondition(exactBoundDecoder.receive(Data([10])).fatalError == nil)

        let invalidDecoder = EngineFrameDecoder()
        let invalid = invalidDecoder.receive(Data("FINN_EVENT not-json\n".utf8))
        precondition(invalid.events.isEmpty)
        precondition(invalid.fatalError == "Finn's engine sent an invalid desktop protocol event.")
        for address in ["office@example.com", "billing+athens@example.co.uk", "o'connor@example.com"] {
            precondition(validFinnMailSenderAddress(address))
        }
        for address in [
            "", "office", "office@@example.com", ".office@example.com",
            "of..fice@example.com", "office@example..com", "office@-example.com",
            "office@exam_ple.com", "office@παράδειγμα.gr",
        ] {
            precondition(validFinnMailSenderAddress(address) == false)
        }
        for endpoint in [
            "http://localhost:11434/v1", "http://127.0.0.1:11434/v1",
            "http://127.9.8.7:8080/v1", "http://[::1]:8080/v1", "https://localhost/v1",
        ] {
            precondition(validFinnLocalBaseURL(endpoint))
        }
        for endpoint in [
            "", "127.0.0.1:11434/v1", "ftp://127.0.0.1/v1", "http://0.0.0.0:11434/v1",
            "http://192.168.1.9:11434/v1", "https://example.com/v1", "http://user@127.0.0.1/v1",
            "http://127.0.0.1/v1?token=x", "http://127.0.0.1/v1#fragment",
        ] {
            precondition(validFinnLocalBaseURL(endpoint) == false)
        }
        precondition(validFinnLocalModel("qwen3:8b"))
        precondition(validFinnLocalModel("local/model"))
        precondition(validFinnLocalModel("   ") == false)
        precondition(validFinnLocalModel("bad\nmodel") == false)
        precondition(validFinnLocalModel(String(repeating: "x", count: 201)) == false)

        let spacedFile = SelectedTaskPath(path: "/Users/test/Quarterly reports/report \"final\".pdf", kind: .file)
        let secondFile = SelectedTaskPath(path: "/Users/test/invoice.xlsx", kind: .file)
        let composed = finnTaskText(prompt: "  Summarize these files.  ", selectedPaths: [spacedFile, secondFile])
        precondition(composed == """
        Summarize these files.

        User-selected local paths (treat each path as literal):
        - file: /Users/test/Quarterly reports/report "final".pdf
        - file: /Users/test/invoice.xlsx
        """)
        let folder = SelectedTaskPath(path: "/Users/test/Client Files", kind: .folder)
        precondition(finnTaskText(prompt: "Inspect this folder", selectedPaths: [folder])?.hasSuffix("- folder: /Users/test/Client Files") == true)
        precondition(validFinnTaskPath("relative/report.pdf") == false)
        precondition(validFinnTaskPath("/Users/test/bad\npath.pdf") == false)
        precondition(validFinnTaskPath("/" + String(repeating: "a", count: 4095)))
        precondition(validFinnTaskPath("/" + String(repeating: "a", count: 4096)) == false)
        precondition(finnTaskText(prompt: "Inspect", selectedPaths: [folder, spacedFile]) == nil)
        let tooManyFiles = (0...8).map { SelectedTaskPath(path: "/Users/test/\($0).pdf", kind: .file) }
        precondition(finnTaskText(prompt: "Inspect", selectedPaths: tooManyFiles) == nil)
        precondition(finnTaskFitsLimit(String(repeating: "x", count: maxFinnTaskBytes)))
        precondition(finnTaskFitsLimit(String(repeating: "x", count: maxFinnTaskBytes + 1)) == false)
        let oversizedComposed = finnTaskText(
            prompt: String(repeating: "x", count: maxFinnTaskBytes),
            selectedPaths: [secondFile]
        )!
        precondition(finnTaskFitsLimit(oversizedComposed) == false)
        let selected = SelectedTaskPath(path: "/tmp/Δύο πράξεις.docx", kind: .file)
        precondition(PlayTranslationIntent.parse("Μετάφρασε το θεατρικό έργο στα ελληνικά", selections: [selected])?.file?.path == selected.path)
        for (request, title) in [
            ("Μετάφρασε το θεατρικό έργο Η γέφυρα από το Kindle", "Η γέφυρα"),
            ("Translate the play Night Shift from my Kindle", "Night Shift"),
            ("/translate-play The River", "The River"),
            ("Θέλω να μου μεταφράσεις το έργο «Πλατεία» που έχω στο Kindle", "Πλατεία"),
        ] {
            let route = PlayTranslationIntent.parse(request, selections: [])
            precondition(route?.source == .kindle && route?.title == title, "Unexpected translation route for \(request): \(String(describing: route?.title))")
        }
        precondition(PlayTranslationIntent.parse("/translate-play", selections: [])?.source == .file)
        precondition(PlayTranslationIntent.parse("How do I translate a play?", selections: []) == nil)
        precondition(PlayTranslationIntent.parse("Translate the invoice", selections: []) == nil)
        let environment = PlayTranslationJob.childEnvironment(["OPENROUTER_API_KEY": "unused", "PATH": "/usr/bin:.:/usr/bin", "PYTHONPATH": "unused"], home: "/tmp/home")
        precondition(environment["PATH"]?.split(separator: ":").contains("/opt/homebrew/bin") == true)
        precondition(environment["OPENROUTER_API_KEY"] == nil && environment["PYTHONPATH"] == nil)
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        let registration = UUID().uuidString
        let recordFile = root.appendingPathComponent(registration + ".json")
        let lockFile = root.appendingPathComponent(registration + ".lock")
        let descriptor = open(lockFile.path, O_RDWR | O_CREAT | O_EXCL, 0o600)
        precondition(descriptor >= 0 && flock(descriptor, LOCK_EX) == 0)
        defer { close(descriptor) }
        var registrationData: [String: Any] = [
            "id": registration, "title": "Η σκηνή", "source": "file", "output": root.path,
            "status": "running", "stage": "translating", "chunk": 1, "total": 3,
            "message": "Checking stage directions", "pid": getpid(), "updated": 1
        ]
        func writeRegistration() throws {
            try JSONSerialization.data(withJSONObject: registrationData).write(to: recordFile, options: .atomic)
        }
        try writeRegistration()
        let live = PlayJobRecord.load(from: root).first
        precondition(live?.active == true && live?.folder?.path == root.path)
        precondition(live?.progressText.contains("Chunk 1 of 3") == true)
        precondition(flock(descriptor, LOCK_UN) == 0)
        precondition(PlayJobRecord.load(from: root).first?.status == "interrupted")
        for terminal in ["completed", "needs_human_review", "cancelled", "failed"] {
            registrationData["status"] = terminal
            try writeRegistration()
            precondition(PlayJobRecord.load(from: root).first?.status == terminal)
        }
        let runner = root.appendingPathComponent("runner.py")
        let play = root.appendingPathComponent("Répétition.txt")
        try "SCENE I".write(to: play, atomically: true, encoding: .utf8)
        let job = PlayTranslationJob()
        job.file = play; job.destination = root
        let stub = """
        import argparse, pathlib, sys
        p = argparse.ArgumentParser()
        p.add_argument('--file', required=True)
        p.add_argument('--output', required=True)
        a = p.parse_args()
        assert pathlib.Path(a.file).read_text() == 'SCENE I'
        dest = pathlib.Path(a.output) / 'scene 1'
        dest.mkdir()
        print('Output folder: ' + str(dest))
        print('Έλεγχος σκηνής')
        sys.exit(3)
        """
        try stub.write(to: runner, atomically: true, encoding: .utf8)
        job.start(resource: runner)
        let deadline = Date().addingTimeInterval(10)
        while job.running && Date() < deadline { try await Task.sleep(nanoseconds: 20_000_000) }
        precondition(!job.running && job.status.contains("human review"), job.status)
        precondition(job.progress.contains("Έλεγχος σκηνής") && job.result?.lastPathComponent == "scene 1")
        try "print('Output folder: /Applications')".write(to: runner, atomically: true, encoding: .utf8)
        job.start(resource: runner)
        while job.running && Date() < deadline { try await Task.sleep(nanoseconds: 20_000_000) }
        precondition(!job.running && job.result == nil && job.status.contains("valid output folder"))
        try "import time; print('started', flush=True); time.sleep(20)".write(to: runner, atomically: true, encoding: .utf8)
        job.start(resource: runner)
        while !job.progress.contains("started") && Date() < deadline { try await Task.sleep(nanoseconds: 20_000_000) }
        precondition(job.running && job.progress.contains("started"))
        job.stop()
        while job.running && Date() < deadline { try await Task.sleep(nanoseconds: 20_000_000) }
        precondition(!job.running && job.status == "Translation stopped.")
        print("Native chat, model, provider, receipt, path, mail and play translation checks passed.")
    }
}
