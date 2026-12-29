import FluidAudio
@preconcurrency import CoreML
import Foundation

/// Words to keep from a decoded window, in seconds from its start. A caller
/// decodes long recordings as windows with context on both sides of each cut;
/// only words that start inside the window's own span are kept. `end == nil`
/// keeps everything after `start`.
struct KeepSpan: Equatable, Sendable {
    let start: Double
    let end: Double?

    func contains(_ seconds: Double) -> Bool {
        // Emission times are quantized to 80 ms frames; a word starting at the
        // span start belongs to it.
        seconds >= start - 0.001 && (end.map { seconds < $0 } ?? true)
    }

    /// Whole words whose first token starts inside the span. A token that
    /// begins with a space starts a word; other pieces continue it.
    func keptTimings(_ timings: [TokenTiming]) -> [TokenTiming] {
        var keeping = false
        return timings.enumerated().filter { index, timing in
            if index == 0 || timing.token.hasPrefix(" ") {
                keeping = contains(timing.startTime)
            }
            return keeping
        }.map(\.element)
    }
}

struct StageDurations: Sendable {
    var modelPreparationMilliseconds = 0.0
    var transcriptionMilliseconds = 0.0
}

/// A transcript for the Rust side, which applies the vocabulary.
struct TranscriptionOutput: Sendable {
    let text: String
    /// The tokens of `text`, each with when it was spoken.
    let tokens: [TokenTiming]
    /// False when the model heard no words in the whole window. With a keep
    /// span, `text` can be empty while this is true: the words fell outside it.
    let windowHasWords: Bool
    let durations: StageDurations
}

enum ShimError: LocalizedError {
    case modelsDirNotSet
    case notInstalled
    case noSpeech
    case unknownModel

    var errorDescription: String? {
        switch self {
        case .modelsDirNotSet:
            return "tm_asr_set_models_dir was not called before use."
        case .notInstalled:
            return "Download the Parakeet models before transcribing."
        case .noSpeech:
            return "The transcript was empty."
        case .unknownModel:
            return "Unknown speech model id."
        }
    }
}

/// Parakeet v3's vocabulary has no "&", so its fine-tunes spell "P&L" as
/// "P<unk>L". An unknown token between capitals becomes "&"; any other is
/// dropped.
enum Ampersands {
    static let unknown = "<unk>"

    static func restore(text: String, tokenTimings: [TokenTiming]) -> (String, [TokenTiming]) {
        guard text.contains(unknown) else { return (text, tokenTimings) }
        let timings = tokenTimings.enumerated().compactMap { index, timing -> TokenTiming? in
            guard timing.token == unknown else { return timing }
            let before = index > 0 ? tokenTimings[index - 1].token : ""
            let after = index + 1 < tokenTimings.count ? tokenTimings[index + 1].token : ""
            guard joinsCapitals(before, after) else { return nil }
            return TokenTiming(
                token: "&", tokenId: timing.tokenId, startTime: timing.startTime,
                endTime: timing.endTime, confidence: timing.confidence
            )
        }
        let parts = text.components(separatedBy: unknown)
        var restored = parts[0]
        for (before, after) in zip(parts, parts.dropFirst()) {
            if joinsCapitals(before, after) { restored += "&" }
            restored += after
        }
        let collapsed = restored.split(separator: " ", omittingEmptySubsequences: true).joined(separator: " ")
        return (collapsed, timings)
    }

    /// Whether `before` ends and `after` starts with a capital, with no space.
    private static func joinsCapitals(_ before: String, _ after: String) -> Bool {
        guard let last = before.last, let first = after.first else { return false }
        return last.isUppercase && first.isUppercase
    }
}

/// A loaded speech model: FluidAudio's TDT manager, which decodes a window to
/// text plus the token timings that keep spans align against.
struct SpeechEngine: Sendable {
    let manager: AsrManager

    /// Both packages have Parakeet Ultra's decoder and joint, so they load
    /// with its contract.
    static func load(_ model: SpeechModel, from directory: URL) async throws -> SpeechEngine {
        // INT8 encoding uses the Neural Engine; FluidAudio keeps decoder steps on CPU.
        let configuration = MLModelConfiguration()
        configuration.computeUnits = .cpuAndNeuralEngine
        let models = try AsrModels.loadLocal(
            from: directory, version: .ultra, configuration: configuration
        )
        let manager = AsrManager()
        try await manager.loadModels(models)
        return SpeechEngine(manager: manager)
    }

    func transcribeWithTimings(_ samples: [Float]) async throws -> (text: String, tokenTimings: [TokenTiming]) {
        // A fresh decoder state per window: windows are independent decodes.
        var state = TdtDecoderState.make(decoderLayers: AsrModelVersion.ultra.decoderLayers)
        let result = try await manager.transcribe(samples, decoderState: &state)
        return Ampersands.restore(text: result.text, tokenTimings: result.tokenTimings ?? [])
    }

    func cleanup() async {
        await manager.cleanup()
    }
}

/// Owns the loaded speech engine and its CoreML models. Serializes access
/// as an actor and keeps the manager warm between dictations, reloading only when
/// the model directory changes. The reference app's in-flight-task dedup is not
/// carried over: the shim's C entry points are serialized by a lock, so a load can
/// never race another call to the same entry point. A preload loads outside
/// the lock and only hands its engine over through `stage`.
actor ShimRuntime {
    private struct TimedTranscription: Sendable {
        let text: String
        let tokens: [TokenTiming]
        let milliseconds: Double
        /// Whether the decoded window had any words before the keep span applied.
        let windowHasWords: Bool
    }

    private var speechManager: SpeechEngine?
    private var loadedDirectory: URL?
    private var loadedModel: SpeechModel?
    /// An engine preloaded ahead of a switch; loading that model adopts it.
    private var staged: (model: SpeechModel, directory: URL, engine: SpeechEngine)?

    /// Transcribes without applying vocabulary.
    func transcribe(
        samples: [Float],
        model: SpeechModel,
        directory: URL,
        keep: KeepSpan?
    ) async throws -> TranscriptionOutput {
        try Task.checkCancellation()
        let clock = ContinuousClock()
        var durations = StageDurations()
        let modelPreparationStartedAt = clock.now
        let manager = try await speechManager(for: model, directory: directory)
        try Task.checkCancellation()
        durations.modelPreparationMilliseconds = Self.milliseconds(
            from: modelPreparationStartedAt,
            to: clock.now
        )
        let transcription = try await Self.transcribe(samples: samples, manager: manager, keep: keep)
        durations.transcriptionMilliseconds = transcription.milliseconds
        return TranscriptionOutput(
            text: transcription.text,
            tokens: transcription.tokens,
            windowHasWords: transcription.windowHasWords,
            durations: durations
        )
    }

    /// Use only the active engine. Never load or adopt a staged model for silence.
    func keepWarm(directory: URL) async throws {
        guard let speechManager, loadedDirectory == directory,
              loadedModel?.folder == directory.lastPathComponent else { return }
        _ = try await speechManager.transcribeWithTimings(Array(repeating: 0, count: 16_000))
    }

    /// Loads the speech model before recording can be advertised as ready.
    func prewarm(model: SpeechModel, directory: URL) async throws {
        _ = try await speechManager(for: model, directory: directory)
    }

    /// Keeps a preloaded engine until loading its model adopts it, replacing
    /// any earlier one. One for the model already loaded is released instead.
    func stage(_ engine: SpeechEngine, model: SpeechModel, directory: URL) async {
        if loadedModel == model && loadedDirectory == directory {
            await engine.cleanup()
            return
        }
        let previous = staged?.engine
        staged = (model, directory, engine)
        await previous?.cleanup()
    }

    /// Unloads `model` if it is loaded or staged, before its files are deleted.
    func unload(ifLoaded model: SpeechModel) async {
        if staged?.model == model {
            let engine = staged?.engine
            staged = nil
            await engine?.cleanup()
        }
        if loadedModel == model { await unload() }
    }

    func unload() async {
        let stagedEngine = staged?.engine
        staged = nil
        await stagedEngine?.cleanup()
        let previous = speechManager
        speechManager = nil
        loadedDirectory = nil
        loadedModel = nil
        await previous?.cleanup()
    }

    private static func transcribe(
        samples: [Float],
        manager: SpeechEngine,
        keep: KeepSpan?
    ) async throws -> TimedTranscription {
        try Task.checkCancellation()
        let clock = ContinuousClock()
        let startedAt = clock.now
        let result = try await manager.transcribeWithTimings(samples)
        try Task.checkCancellation()
        let elapsed = milliseconds(from: startedAt, to: clock.now)
        let windowHasWords = !result.text.trimmingCharacters(in: .whitespaces).isEmpty
        guard let keep else {
            return TimedTranscription(
                text: result.text, tokens: result.tokenTimings,
                milliseconds: elapsed, windowHasWords: windowHasWords
            )
        }
        // The kept text is rebuilt from its tokens.
        let kept = keep.keptTimings(result.tokenTimings)
        return TimedTranscription(
            text: kept.map(\.token).joined().trimmingCharacters(in: .whitespaces),
            tokens: kept,
            milliseconds: elapsed,
            windowHasWords: windowHasWords
        )
    }

    private func speechManager(for model: SpeechModel, directory: URL) async throws -> SpeechEngine {
        if let speechManager, loadedDirectory == directory, loadedModel == model {
            return speechManager
        }
        // Switching models releases the previous one first, so the runtime
        // never holds two loaded engines (a staged one waits for its switch).
        let previous = speechManager
        speechManager = nil
        loadedDirectory = nil
        loadedModel = nil
        await previous?.cleanup()
        let loaded: SpeechEngine
        if let ready = staged, ready.model == model, ready.directory == directory {
            staged = nil
            loaded = ready.engine
        } else {
            // Downloads and installation checks belong to setup, not dictation.
            loaded = try await SpeechEngine.load(model, from: directory)
        }
        speechManager = loaded
        loadedDirectory = directory
        loadedModel = model
        return loaded
    }

    private static func milliseconds(
        from start: ContinuousClock.Instant,
        to end: ContinuousClock.Instant
    ) -> Double {
        let duration = start.duration(to: end)
        return Double(duration.components.seconds) * 1_000
            + Double(duration.components.attoseconds) / 1_000_000_000_000_000
    }
}
