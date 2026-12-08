// Typist's bridge to Apple's on-device model (FoundationModels, macOS 26).
//
// `typist-helper check` prints {"available": true} or {"available": false, "reason": "..."}.
// `typist-helper` reads {"instructions": "...", "prompt": "..."} on stdin and streams NDJSON on stdout:
// {"type":"text","text":<the answer so far>} lines, then {"type":"done"} or {"type":"error","error":<key>}.
// Built by build.rs at release time and shipped signed as the app's externalBin; no network, no files.

import Foundation
import FoundationModels
import NaturalLanguage
import Translation

struct Request: Decodable {
    let instructions: String
    let prompt: String
}

func emit(_ object: [String: Any]) {
    guard let data = try? JSONSerialization.data(withJSONObject: object),
          let line = String(data: data, encoding: .utf8) else { return }
    FileHandle.standardOutput.write((line + "\n").data(using: .utf8)!)
}

func unavailableReason() -> String? {
    switch SystemLanguageModel.default.availability {
    case .available:
        return nil
    case .unavailable(.deviceNotEligible):
        return "device"
    case .unavailable(.appleIntelligenceNotEnabled):
        return "disabled"
    case .unavailable(.modelNotReady):
        return "notready"
    case .unavailable:
        return "unavailable"
    }
}

func errorKey(_ error: Error) -> String {
    if let e = error as? LanguageModelSession.GenerationError {
        switch e {
        case .exceededContextWindowSize: return "toolong"
        case .guardrailViolation, .refusal: return "refused"
        case .unsupportedLanguageOrLocale: return "language"
        case .rateLimited, .concurrentRequests: return "busy"
        default: return "failed"
        }
    }
    return "failed"
}

// -- `typist-helper serve`: resident, for typing suggestions --------------------------------------------
//
// One NDJSON request per stdin line, so the process and the model stay loaded between pauses:
//   {"op":"check"}                                  -> {"op":"check","available":..,"reason":..}
//   {"op":"prewarm","instructions":".."}            -> nothing; readies a session for the next request
//                                                      with these instructions (one kept per instructions)
//   {"op":"complete","id":N,"instructions":"..","prompt":"..","maxTokens":T,"maxWords":W}
//       -> {"id":N,"type":"text","text":<so far>}..., then {"id":N,"type":"done"} or {"id":N,"type":"error",..}
//   {"op":"cancel","id":N}                          -> stops request N; it ends with "cancelled"
//   {"op":"translate","id":N,"text":"..","target":"en"}
//       -> {"id":N,"type":"translated","text":..} or {"id":N,"type":"error","error":"same"|"nopack"|"unsupported"|"language"|"failed"}
//   {"op":"pack","id":N,"target":"en"}              -> {"id":N,"type":"pack","status":"installed"|"supported"|"unsupported","source":..}
// Translation uses installed languages only (TranslationSession(installedSource:)), so nothing is
// ever downloaded from here: a missing language is "nopack", and only the person adds it.
// maxWords 0 streams to the end (the ;; rewrite); else generation stops after the first line or
// that many words (a suggestion).
// A new complete cancels the one in flight. Each request gets a fresh session, so nothing typed
// carries into the next one. Ends when stdin closes.

struct ServeRequest: Decodable {
    let op: String
    let id: Int?
    let instructions: String?
    let prompt: String?
    let maxTokens: Int?
    let maxWords: Int?
    let text: String?
    let target: String?
}

/// Same language: the language code, and the script too where one language has two (zh-Hans, zh-Hant).
func sameLanguage(_ a: Locale.Language, _ b: Locale.Language) -> Bool {
    guard a.languageCode == b.languageCode else { return false }
    guard let sa = a.script, let sb = b.script else { return true }
    return sa == sb
}

func translate(_ server: Server, _ id: Int, _ text: String, _ targetCode: String) async {
    let target = Locale.Language(identifier: targetCode)
    let recognizer = NLLanguageRecognizer()
    recognizer.processString(text)
    guard let detected = recognizer.dominantLanguage else {
        return server.send(["id": id, "type": "error", "error": "language"])
    }
    let source = Locale.Language(identifier: detected.rawValue)
    if sameLanguage(source, target) {
        return server.send(["id": id, "type": "error", "error": "same"])
    }
    switch await LanguageAvailability().status(from: source, to: target) {
    case .installed:
        do {
            let session = TranslationSession(installedSource: source, target: target)
            let r = try await session.translate(text)
            server.send(["id": id, "type": "translated", "text": r.targetText])
        } catch {
            server.send(["id": id, "type": "error", "error": "failed"])
        }
    case .supported:
        server.send(["id": id, "type": "error", "error": "nopack"])
    default:
        server.send(["id": id, "type": "error", "error": "unsupported"])
    }
}

/// The pack for `target` from the Mac's first preferred language that isn't it (else English).
func pack(_ server: Server, _ id: Int, _ targetCode: String) async {
    let target = Locale.Language(identifier: targetCode)
    let source = Locale.preferredLanguages.map { Locale.Language(identifier: $0) }.first { !sameLanguage($0, target) }
        ?? Locale.Language(identifier: targetCode.hasPrefix("en") ? "zh-Hans" : "en")
    let status: String
    switch await LanguageAvailability().status(from: source, to: target) {
    case .installed: status = "installed"
    case .supported: status = "supported"
    default: status = "unsupported"
    }
    server.send(["id": id, "type": "pack", "status": status, "source": source.minimalIdentifier])
}

final class Server: @unchecked Sendable {
    private let lock = NSLock()
    private var warm: [String: LanguageModelSession] = [:]
    private var current: (Int, Task<Void, Never>)?

    func send(_ object: [String: Any]) {
        lock.lock()
        defer { lock.unlock() }
        emit(object)
    }

    func prewarm(_ instructions: String) {
        lock.lock()
        defer { lock.unlock() }
        if warm[instructions] != nil { return }
        // Suggestions and the rewrite: two instructions in use, so this never grows past a few.
        if warm.count >= 4 { warm.removeAll() }
        let s = LanguageModelSession(instructions: instructions)
        s.prewarm()
        warm[instructions] = s
    }

    private func session(_ instructions: String) -> LanguageModelSession {
        lock.lock()
        defer { lock.unlock() }
        if let w = warm.removeValue(forKey: instructions) {
            return w
        }
        return LanguageModelSession(instructions: instructions)
    }

    func cancel(_ id: Int?) {
        lock.lock()
        defer { lock.unlock() }
        if let c = current, id == nil || c.0 == id {
            c.1.cancel()
            current = nil
        }
    }

    func complete(_ r: ServeRequest) {
        guard let id = r.id, let prompt = r.prompt else { return send(["type": "error", "error": "input"]) }
        cancel(nil)
        if let reason = unavailableReason() { return send(["id": id, "type": "error", "error": reason]) }
        let instructions = r.instructions ?? ""
        let s = session(instructions)
        let maxWords = r.maxWords ?? 10
        let options = GenerationOptions(samplingMode: .greedy, maximumResponseTokens: r.maxTokens ?? 24)
        let task = Task {
            do {
                for try await snapshot in s.streamResponse(to: prompt, options: options) {
                    if Task.isCancelled { break }
                    let text = snapshot.content
                    self.send(["id": id, "type": "text", "text": text])
                    // The first line and a few words are all a suggestion shows: stop generating there.
                    if maxWords > 0 && (text.contains("\n") || text.split(whereSeparator: { $0 == " " }).count > maxWords) { break }
                }
                self.send(Task.isCancelled ? ["id": id, "type": "error", "error": "cancelled"] : ["id": id, "type": "done"])
            } catch {
                self.send(["id": id, "type": "error", "error": Task.isCancelled ? "cancelled" : errorKey(error)])
            }
            // The next pause finds a session already warm.
            self.prewarm(instructions)
        }
        lock.lock()
        current = (id, task)
        lock.unlock()
    }
}

if CommandLine.arguments.dropFirst().first == "serve" {
    let server = Server()
    for try await line in FileHandle.standardInput.bytes.lines {
        guard let data = line.data(using: .utf8), let r = try? JSONDecoder().decode(ServeRequest.self, from: data) else { continue }
        switch r.op {
        case "check":
            if let reason = unavailableReason() {
                server.send(["op": "check", "available": false, "reason": reason])
            } else {
                server.send(["op": "check", "available": true])
            }
        case "prewarm":
            if unavailableReason() == nil { server.prewarm(r.instructions ?? "") }
        case "complete":
            server.complete(r)
        case "cancel":
            server.cancel(r.id)
        case "translate":
            guard let id = r.id, let text = r.text, let target = r.target else { continue }
            Task { await translate(server, id, text, target) }
        case "pack":
            guard let id = r.id, let target = r.target else { continue }
            Task { await pack(server, id, target) }
        default:
            continue
        }
    }
    server.cancel(nil)
    exit(0)
}

if CommandLine.arguments.dropFirst().first == "check" {
    if let reason = unavailableReason() {
        emit(["available": false, "reason": reason])
    } else {
        emit(["available": true])
    }
    exit(0)
}

let input = FileHandle.standardInput.readDataToEndOfFile()
guard let request = try? JSONDecoder().decode(Request.self, from: input) else {
    emit(["type": "error", "error": "input"])
    exit(2)
}
if let reason = unavailableReason() {
    emit(["type": "error", "error": reason])
    exit(3)
}

// Top-level await: a Task waited on with a semaphore would deadlock, since both need the main actor.
do {
    let session = LanguageModelSession(instructions: request.instructions)
    for try await snapshot in session.streamResponse(to: request.prompt) {
        emit(["type": "text", "text": snapshot.content])
    }
    emit(["type": "done"])
} catch {
    emit(["type": "error", "error": errorKey(error)])
}
