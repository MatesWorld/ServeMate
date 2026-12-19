import FluidAudio
import Foundation

/// The CoreML speech models the shim can run: FluidVoice's Parakeet TDT v3
/// packages with Parakeet Ultra's decoder and joint, loaded through FluidAudio's
/// TDT manager. Every one emits token timings, so keep spans apply unchanged.
enum SpeechModel: String, Sendable {
    case fluidSpeechPro = "fluid-speech-pro"

    /// The folder Rust downloads the package into.
    var folder: String {
        switch self {
        case .fluidSpeechPro: return "fluid-speech-pro-coreml"
        }
    }
}

/// Where a speech package lives.
struct ModelLayout: Sendable {
    let modelsDirectory: URL
    let speechModel: SpeechModel
    let asrDirectory: URL

    init(modelsDirectory: URL, speechModel: SpeechModel = .fluidSpeechPro) {
        self.modelsDirectory = modelsDirectory
        self.speechModel = speechModel
        asrDirectory = modelsDirectory.appendingPathComponent(speechModel.folder, isDirectory: true)
    }

    var asrInstalled: Bool {
        // FluidAudio's v3-family loader names the joint JointDecisionv3; the
        // Rust download saves each package's joint under it.
        let required = [
            ModelNames.ASR.preprocessorFile, ModelNames.ASR.encoderFile,
            ModelNames.ASR.decoderFile, ModelNames.ASR.jointV3File,
            ModelNames.ASR.vocabularyFile,
        ]
        let directory = asrDirectory
        let files = FileManager.default
        return required.allSatisfy { name in
            let path = directory.appendingPathComponent(name)
            if !name.hasSuffix(".mlmodelc") { return files.fileExists(atPath: path.path) }
            guard files.fileExists(atPath: path.appendingPathComponent("coremldata.bin").path),
                  let entries = files.enumerator(at: path, includingPropertiesForKeys: nil) else {
                return false
            }
            return !entries.contains { ($0 as? URL)?.lastPathComponent.hasSuffix(".partial") == true }
        }
    }
}
