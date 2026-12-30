import Foundation

// C ABI over the FluidAudio runtime, consumed by src-tauri/fluid-asr.
//
// Contract:
// - All structured data crosses as JSON C strings; every returned string is
//   malloc'd and must be released with tm_asr_free_string.
// - Calls block until done. Rust may call from several blocking threads at
//   once (a wake-up decode at recording start can overlap the release
//   transcription); a lock runs them one at a time, and a transcription
//   waiting for it still honors cancellation. Cancellation, string disposal,
//   installed-file checks and preloads are exempt so they stay callable while
//   a runtime call is in flight. Rust downloads the models.
// - Errors come back as {"error": {"kind": "...", "message": "..."}} with kind
//   one of: no_speech, not_installed, cancelled, invalid_argument, failed.
// - tm_asr_transcribe applies no vocabulary: Rust does. Its result is
//   {text, tokens: [{text, start_ms, end_ms}], stage_timings}.
// - tm_asr_transcribe takes a keep span in seconds: only words starting in
//   [keep_start, keep_end) are returned. A negative keep_start keeps
//   everything; a negative keep_end keeps everything after keep_start. With
//   a span, text may be empty; no_speech still means a blank window.

// MARK: - Shared state

private final class ShimState: @unchecked Sendable {
    static let shared = ShimState()

    /// Serializes the blocking entry points other than preloads.
    let callLock = NSLock()
    let runtime = ShimRuntime()

    private let stateLock = NSLock()
    private var modelsDirectory: URL?
    private var speechModel: SpeechModel = .fluidSpeechPro
    private var cancellations: [UUID: () -> Void] = [:]

    func setModelsDirectory(_ url: URL) {
        stateLock.lock()
        defer { stateLock.unlock() }
        modelsDirectory = url
    }

    func setSpeechModel(_ model: SpeechModel) {
        stateLock.lock()
        defer { stateLock.unlock() }
        speechModel = model
    }

    func layout() throws -> ModelLayout {
        stateLock.lock()
        defer { stateLock.unlock() }
        guard let modelsDirectory else { throw ShimError.modelsDirNotSet }
        return ModelLayout(modelsDirectory: modelsDirectory, speechModel: speechModel)
    }

    func registerCancel(_ cancel: @escaping () -> Void) -> UUID {
        stateLock.lock()
        defer { stateLock.unlock() }
        let id = UUID()
        cancellations[id] = cancel
        return id
    }

    func unregisterCancel(_ id: UUID) {
        stateLock.lock()
        defer { stateLock.unlock() }
        cancellations[id] = nil
    }

    func cancelAll() {
        stateLock.lock()
        let pending = Array(cancellations.values)
        stateLock.unlock()
        for cancel in pending { cancel() }
    }
}

// MARK: - Sync-over-async bridge

private final class ResultBox<T>: @unchecked Sendable {
    // The semaphore in blockingCall orders set() before take().
    private var value: Result<T, Error>?
    func set(_ newValue: Result<T, Error>) { value = newValue }
    func take() -> Result<T, Error> { value! }
}

/// Runs async work to completion on a detached task while the calling (Rust)
/// thread blocks on a semaphore. Unless `cancelledByCancelAll` is false, the
/// task is registered for tm_asr_cancel, which surfaces as CancellationError
/// from the body.
private func blockingCall<T: Sendable>(
    isCancelled: (() -> Bool)? = nil,
    cancelledByCancelAll: Bool = true,
    _ body: @escaping @Sendable () async throws -> T
) -> Result<T, Error> {
    let semaphore = DispatchSemaphore(value: 0)
    let box = ResultBox<T>()
    let task = Task.detached(priority: .userInitiated) {
        do {
            try Task.checkCancellation()
            box.set(.success(try await body()))
        } catch {
            box.set(.failure(error))
        }
        semaphore.signal()
    }
    let id = cancelledByCancelAll ? ShimState.shared.registerCancel { task.cancel() } : nil
    if let isCancelled {
        // Only this invocation's task is cancelled. The Rust callback remains
        // borrowed until the task has fully settled and this function returns.
        while semaphore.wait(timeout: .now() + .milliseconds(25)) == .timedOut {
            if isCancelled() { task.cancel() }
        }
    } else {
        semaphore.wait()
    }
    if let id { ShimState.shared.unregisterCancel(id) }
    if isCancelled?() == true { return .failure(CancellationError()) }
    return box.take()
}

// MARK: - JSON contract

private struct ErrorBody: Encodable {
    let kind: String
    let message: String
}

private struct ErrorEnvelope: Encodable {
    let error: ErrorBody
}

private struct OkResult: Encodable {
    let ok: Bool
}

private struct StageTimingsResult: Encodable {
    let modelPreparationMs: Double
    let transcriptionMs: Double
}

/// One token of a transcript. A leading space starts a word.
private struct TokenResult: Encodable {
    let text: String
    let startMs: Double
    let endMs: Double
}

private struct TranscribeResult: Encodable {
    let text: String
    let tokens: [TokenResult]
    let stageTimings: StageTimingsResult
}

private func jsonCString(_ value: some Encodable) -> UnsafeMutablePointer<CChar>? {
    let encoder = JSONEncoder()
    encoder.keyEncodingStrategy = .convertToSnakeCase
    guard let data = try? encoder.encode(value),
          let json = String(data: data, encoding: .utf8)
    else {
        return strdup(#"{"error":{"kind":"failed","message":"JSON encoding failed"}}"#)
    }
    return strdup(json)
}

private func errorCString(_ error: Error) -> UnsafeMutablePointer<CChar>? {
    let kind: String
    switch error {
    case is CancellationError:
        kind = "cancelled"
    case ShimError.noSpeech:
        kind = "no_speech"
    case ShimError.notInstalled:
        kind = "not_installed"
    case ShimError.modelsDirNotSet:
        kind = "invalid_argument"
    default:
        kind = "failed"
    }
    return jsonCString(ErrorEnvelope(error: ErrorBody(kind: kind, message: error.localizedDescription)))
}

// MARK: - C entry points

@_cdecl("tm_asr_set_models_dir")
public func tm_asr_set_models_dir(_ path: UnsafePointer<CChar>?) {
    guard let path else { return }
    ShimState.shared.callLock.lock()
    defer { ShimState.shared.callLock.unlock() }
    ShimState.shared.setModelsDirectory(URL(fileURLWithPath: String(cString: path), isDirectory: true))
}

/// Selects the speech model later calls load and check. Unknown ids keep the
/// current model; the next prepare or transcribe swaps the loaded model.
@_cdecl("tm_asr_set_speech_model")
public func tm_asr_set_speech_model(_ id: UnsafePointer<CChar>?) {
    guard let id, let model = SpeechModel(rawValue: String(cString: id)) else { return }
    ShimState.shared.setSpeechModel(model)
}

/// Whether a speech model is installed, independent of the selection.
/// Unknown ids report false. layout() snapshots the directory under its own
/// short-lived state lock: this only reads files, and waiting for the runtime
/// lock would keep startup from enabling the hotkey until prewarm ends.
@_cdecl("tm_asr_model_installed")
public func tm_asr_model_installed(_ id: UnsafePointer<CChar>?) -> Bool {
    guard let id, let model = SpeechModel(rawValue: String(cString: id)),
          let current = try? ShimState.shared.layout() else { return false }
    return ModelLayout(modelsDirectory: current.modelsDirectory, speechModel: model).asrInstalled
}

/// Loads the given model ahead of a switch while the loaded model keeps
/// transcribing (a first load compiles it: about 11 s for Fluid Speech Pro on
/// an M4), then stages it for the runtime to adopt when that model is next
/// loaded. Skips `callLock`: only the hand-over touches the runtime.
@_cdecl("tm_asr_preload_model")
public func tm_asr_preload_model(_ modelID: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>? {
    do {
        let current = try ShimState.shared.layout()
        guard let model = modelID.flatMap({ SpeechModel(rawValue: String(cString: $0)) }) else {
            throw ShimError.unknownModel
        }
        let layout = ModelLayout(modelsDirectory: current.modelsDirectory, speechModel: model)
        guard layout.asrInstalled else { throw ShimError.notInstalled }
        let result: Result<Void, Error> = blockingCall(cancelledByCancelAll: false) {
            let engine = try await SpeechEngine.load(model, from: layout.asrDirectory)
            await ShimState.shared.runtime.stage(
                engine, model: model, directory: layout.asrDirectory
            )
        }
        switch result {
        case .success: return jsonCString(OkResult(ok: true))
        case .failure(let error): return errorCString(error)
        }
    } catch {
        return errorCString(error)
    }
}

/// Removes the given model's speech files. Rust only deletes a model that is
/// not selected; one still loaded (say, by a prewarm from before the switch)
/// is unloaded first.
@_cdecl("tm_asr_delete_model")
public func tm_asr_delete_model(_ modelID: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>? {
    ShimState.shared.callLock.lock()
    defer { ShimState.shared.callLock.unlock() }
    do {
        let current = try ShimState.shared.layout()
        guard let model = modelID.flatMap({ SpeechModel(rawValue: String(cString: $0)) }) else {
            throw ShimError.unknownModel
        }
        let layout = ModelLayout(modelsDirectory: current.modelsDirectory, speechModel: model)
        let _: Result<Void, Error> = blockingCall(cancelledByCancelAll: false) {
            await ShimState.shared.runtime.unload(ifLoaded: model)
        }
        if FileManager.default.fileExists(atPath: layout.asrDirectory.path) {
            try FileManager.default.removeItem(at: layout.asrDirectory)
        }
        return jsonCString(OkResult(ok: true))
    } catch {
        return errorCString(error)
    }
}

/// Loads the selected speech model.
@_cdecl("tm_asr_prepare")
public func tm_asr_prepare() -> UnsafeMutablePointer<CChar>? {
    ShimState.shared.callLock.lock()
    defer { ShimState.shared.callLock.unlock() }
    do {
        let layout = try ShimState.shared.layout()
        let result: Result<Void, Error> = blockingCall {
            try await ShimState.shared.runtime.prewarm(
                model: layout.speechModel, directory: layout.asrDirectory
            )
        }
        switch result {
        case .success: return jsonCString(OkResult(ok: true))
        case .failure(let error): return errorCString(error)
        }
    } catch {
        return errorCString(error)
    }
}

@_cdecl("tm_asr_transcribe")
public func tm_asr_transcribe(
    _ samples: UnsafePointer<Float>?,
    _ length: UInt,
    _ keepStart: Double,
    _ keepEnd: Double,
    _ isCancelled: (@convention(c) (UnsafeMutableRawPointer?) -> Bool)?,
    _ cancellationContext: UnsafeMutableRawPointer?
) -> UnsafeMutablePointer<CChar>? {
    let cancelled = { isCancelled?(cancellationContext) ?? false }
    while !ShimState.shared.callLock.try() {
        if cancelled() { return errorCString(CancellationError()) }
        Thread.sleep(forTimeInterval: 0.025)
    }
    defer { ShimState.shared.callLock.unlock() }
    if cancelled() { return errorCString(CancellationError()) }

    let audio: [Float] = samples.map { Array(UnsafeBufferPointer(start: $0, count: Int(length))) } ?? []
    do {
        let layout = try ShimState.shared.layout()
        let result: Result<TranscriptionOutput, Error> = blockingCall(isCancelled: cancelled) {
            let output = try await ShimState.shared.runtime.transcribe(
                samples: audio,
                model: layout.speechModel,
                directory: layout.asrDirectory,
                keep: keepSpan(start: keepStart, end: keepEnd)
            )
            let text = output.text.trimmingCharacters(in: .whitespacesAndNewlines)
            // no_speech means the whole window was blank; words outside a keep
            // span return an empty text instead, so callers retry only blanks.
            guard !text.isEmpty || output.windowHasWords else { throw ShimError.noSpeech }
            return output
        }
        let output: TranscriptionOutput
        switch result {
        case .success(let value): output = value
        case .failure(let error): return errorCString(error)
        }
        return jsonCString(TranscribeResult(
            text: output.text.trimmingCharacters(in: .whitespacesAndNewlines),
            tokens: output.tokens.map {
                TokenResult(text: $0.token, startMs: $0.startTime * 1_000, endMs: $0.endTime * 1_000)
            },
            stageTimings: StageTimingsResult(
                modelPreparationMs: output.durations.modelPreparationMilliseconds,
                transcriptionMs: output.durations.transcriptionMilliseconds
            )
        ))
    } catch {
        return errorCString(error)
    }
}

/// A negative start keeps the whole window; a negative end keeps everything after start.
private func keepSpan(start: Double, end: Double) -> KeepSpan? {
    guard start >= 0 else { return nil }
    return KeepSpan(start: start, end: end >= 0 ? end : nil)
}

@_cdecl("tm_asr_cancel")
public func tm_asr_cancel() {
    ShimState.shared.cancelAll()
}

@_cdecl("tm_asr_keep_warm")
public func tm_asr_keep_warm(_ folder: UnsafePointer<CChar>?) {
    guard let folder, ShimState.shared.callLock.try() else { return }
    defer { ShimState.shared.callLock.unlock() }
    let directory = URL(fileURLWithPath: String(cString: folder), isDirectory: true)
    let _: Result<Void, Error> = blockingCall {
        try await ShimState.shared.runtime.keepWarm(directory: directory)
    }
}

@_cdecl("tm_asr_unload")
public func tm_asr_unload() {
    ShimState.shared.callLock.lock()
    defer { ShimState.shared.callLock.unlock() }
    let _: Result<Void, Error> = blockingCall {
        await ShimState.shared.runtime.unload()
    }
}

@_cdecl("tm_asr_free_string")
public func tm_asr_free_string(_ pointer: UnsafeMutablePointer<CChar>?) {
    free(pointer)
}
