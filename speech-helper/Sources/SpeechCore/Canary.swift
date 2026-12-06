// Transcription and speech translation in 25 European languages: NVIDIA
// Canary-1B v2 (the int4 Core ML conversion in
// FluidInference/canary-1b-v2-coreml) through FluidAudio's CanaryManager
// (https://github.com/FluidInference/FluidAudio, Apache-2.0).
//
// Canary is not a streaming model: it decodes whole windows of up to 15 s.
// Live, a `CanarySession` runs Silero VAD over the stream and decodes each
// phrase once the speaker pauses (or a long monologue reaches ~14 s), so text
// arrives a phrase at a time instead of a word at a time.
//
// The models are loaded here rather than with `CanaryModels.load`, which pins
// the encoder and decoder to the Neural Engine: on macOS 26 the Neural Engine
// compiler fails on the int4 encoder after hours and retries on every load,
// while the GPU loads it in seconds.

import CoreML
import FluidAudio
import Foundation

/// The language people speak and the language the transcript is written in.
/// Canary transcribes (the same language) or translates to or from English;
/// it cannot translate between two other languages.
public struct LanguagePair: Equatable, Sendable, CustomStringConvertible {
    public let spoken: CanaryLanguage
    public let transcript: CanaryLanguage

    public init(spoken: CanaryLanguage, transcript: CanaryLanguage) throws {
        guard spoken == transcript || spoken == .english || transcript == .english else {
            throw HelperError.badRequest(
                "Canary translates only to or from English, not \(spoken.rawValue) to \(transcript.rawValue)")
        }
        self.spoken = spoken
        self.transcript = transcript
    }

    /// ISO 639-1 codes, as the app sends them.
    public static func parse(spoken: String, transcript: String) throws -> LanguagePair {
        guard let from = CanaryLanguage(rawValue: spoken.lowercased()) else {
            throw HelperError.badRequest("unsupported spoken language \"\(spoken)\"")
        }
        guard let to = CanaryLanguage(rawValue: transcript.lowercased()) else {
            throw HelperError.badRequest("unsupported transcript language \"\(transcript)\"")
        }
        return try LanguagePair(spoken: from, transcript: to)
    }

    public var description: String { "\(spoken.rawValue)→\(transcript.rawValue)" }
}

/// The JSON header of `transcribe_language`: `{"spoken":"nl","transcript":"en"}`,
/// sent as a little-endian u32 length, the JSON, then f32 samples at 16 kHz.
public struct LanguageTranscribeRequest {
    public let languages: LanguagePair
    public let samples: [Float]

    public static func parse(_ payload: Data) throws -> LanguageTranscribeRequest {
        let bytes = [UInt8](payload)
        guard bytes.count >= 4 else { throw HelperError.badRequest("no language header length") }
        let length = Int(UInt32(bytes[0]) | UInt32(bytes[1]) << 8 | UInt32(bytes[2]) << 16 | UInt32(bytes[3]) << 24)
        guard length <= bytes.count - 4 else { throw HelperError.badRequest("the language header runs past the payload") }
        guard let object = try? JSONSerialization.jsonObject(with: Data(bytes[4..<(4 + length)])) as? [String: Any],
              let spoken = object["spoken"] as? String,
              let transcript = object["transcript"] as? String
        else { throw HelperError.badRequest("the language header needs \"spoken\" and \"transcript\"") }
        let audio = Request(op: .transcribe, id: 0, payload: Data(bytes[(4 + length)...]))
        return LanguageTranscribeRequest(
            languages: try LanguagePair.parse(spoken: spoken, transcript: transcript), samples: audio.samples)
    }

    public static func encoded(spoken: String, transcript: String, samples: [Float]) -> Data {
        let json = (try? JSONSerialization.data(withJSONObject: ["spoken": spoken, "transcript": transcript])) ?? Data()
        var data = Data()
        withUnsafeBytes(of: UInt32(json.count).littleEndian) { data.append(contentsOf: $0) }
        data.append(json)
        for sample in samples {
            withUnsafeBytes(of: sample.bitPattern.littleEndian) { data.append(contentsOf: $0) }
        }
        return data
    }
}

/// Canary's models, loaded once, and a manager per language pair (a manager
/// is its models plus the decoder prompt that names the languages).
public final class CanaryEngine: @unchecked Sendable {
    public let models: CanaryModels
    public let compute: ComputeChoice
    private let lock = NSLock()
    private var managers: [String: CanaryManager] = [:]

    public init(models: CanaryModels, compute: ComputeChoice) {
        self.models = models
        self.compute = compute
    }

    /// Load the int4 models from the app's directory. The preprocessor runs
    /// on the CPU (FluidAudio's choice: its fp32 power spectrum overflows
    /// fp16); the rest on `compute`.
    public static func load(directory: URL, compute: ComputeChoice) throws -> CanaryEngine {
        let started = Date()
        try ModelLayout.require(ModelLayout.canaryFiles, in: directory)
        func model(_ name: String, _ units: MLComputeUnits) throws -> MLModel {
            let configuration = MLModelConfiguration()
            configuration.computeUnits = units
            return try MLModel(contentsOf: directory.appendingPathComponent(name), configuration: configuration)
        }
        let models = CanaryModels(
            preprocessor: try model(ModelNames.Canary.preprocessorFile, .cpuOnly),
            encoder: try model(ModelNames.Canary.encoderInt4 + ".mlmodelc", compute.units),
            decoder: try model(ModelNames.Canary.decoderInt4 + ".mlmodelc", compute.units),
            projection: try model(ModelNames.Canary.projectionFile, compute.units),
            tokenizer: try Tokenizer(vocabPath: directory.appendingPathComponent(ModelNames.Canary.vocabularyFile)))
        logLine("loaded Canary-1B v2 int4 (\(compute.rawValue)) in \(Int(millis(since: started))) ms")
        return CanaryEngine(models: models, compute: compute)
    }

    public func manager(for languages: LanguagePair) throws -> CanaryManager {
        lock.lock()
        defer { lock.unlock() }
        if let manager = managers[languages.description] { return manager }
        let manager = try CanaryManager(models: models, source: languages.spoken, target: languages.transcript)
        managers[languages.description] = manager
        return manager
    }

    /// One second of silence through the models, so the first phrase does
    /// not pay for the GPU's first-prediction setup.
    public func warmUp(_ languages: LanguagePair) async throws {
        _ = try await manager(for: languages).transcribe(audio: [Float](repeating: 0, count: CanaryConfig.sampleRate))
    }

    /// Text for up to 15 s of 16 kHz audio, or longer audio split at the
    /// pauses `vad` finds (translated text cannot be merged across
    /// overlapping windows the way FluidAudio merges a transcript).
    public func transcribe(_ samples: [Float], languages: LanguagePair, vad: VadManager?) async throws -> String {
        if samples.isEmpty { return "" }
        let manager = try manager(for: languages)
        let text: String
        if samples.count > CanaryConfig.maxSamples, let vad {
            text = try await manager.transcribe(audio: samples, vad: vad)
        } else {
            text = try await manager.transcribe(audio: samples)
        }
        return RepetitionGuard.collapse(text.trimmingCharacters(in: .whitespacesAndNewlines))
    }
}

/// Canary's decoder can fall into a loop on noise, music or a word said
/// over and over ("go, go, go, ..." until it runs out of steps). A run of
/// the same one to four words repeated more than `maxRepeats` times keeps
/// only its first `maxRepeats` copies.
public enum RepetitionGuard {
    public static let maxRepeats = 3

    public static func collapse(_ text: String) -> String {
        let words = text.split(whereSeparator: \.isWhitespace).map(String.init)
        let keys = words.map { word in
            word.lowercased().filter { $0.isLetter || $0.isNumber }
        }
        var kept: [String] = []
        var index = 0
        while index < words.count {
            var skipped = false
            for size in 1...4 where index + size * (maxRepeats + 1) <= words.count {
                let unit = keys[index..<(index + size)]
                if unit.allSatisfy(\.isEmpty) { continue }
                var copies = 1
                while index + (copies + 1) * size <= words.count,
                      keys[(index + copies * size)..<(index + (copies + 1) * size)].elementsEqual(unit)
                {
                    copies += 1
                }
                if copies > maxRepeats {
                    kept.append(contentsOf: words[index..<(index + maxRepeats * size)])
                    index += copies * size
                    skipped = true
                    break
                }
            }
            if !skipped {
                kept.append(words[index])
                index += 1
            }
        }
        return kept.joined(separator: " ")
    }
}

/// Where a live Canary stream cuts its audio into phrases, from Silero's
/// speech probability per 256 ms chunk. Pure, so it can be tested.
public enum PhraseCutter {
    /// Silero hysteresis, as the batch role uses it.
    public static let speech: Float = 0.5
    public static let silence: Float = 0.35
    /// Silent chunks after speech that end a phrase (~0.5 s).
    public static let pauseChunks = 2
    /// The longest phrase: 54 chunks are 13.8 s, inside Canary's 15 s window.
    public static let maxChunks = 54
    /// A forced cut in a monologue falls no earlier than this (~6 s).
    public static let minForcedChunks = 24

    /// How many leading chunks to take as the next block, or nil to wait for
    /// more audio. A block without speech is dropped rather than decoded.
    /// `finished`: no more audio is coming, so everything goes.
    public static func nextCut(_ probabilities: [Float], finished: Bool) -> Int? {
        let count = probabilities.count
        guard count > 0 else { return nil }
        guard let firstSpeech = probabilities.firstIndex(where: { $0 >= speech }) else {
            // Only quiet so far: drop it, keeping the last chunk as lead-in.
            if finished { return count }
            return count > 1 ? count - 1 : nil
        }
        // Leading quiet beyond one chunk of lead-in only fills the window.
        if firstSpeech > 1 { return firstSpeech - 1 }
        if finished && count <= maxChunks { return count }

        // The latest pause that ends a phrase within the window: cut after
        // its first silent chunk, so the rest leads into the next phrase.
        var cut: Int?
        var run = 0
        for index in firstSpeech..<count {
            if probabilities[index] < silence {
                run += 1
                let pauseStart = index - run + 1
                if run >= pauseChunks, pauseStart > firstSpeech, pauseStart + 1 <= maxChunks {
                    cut = pauseStart + 1
                }
            } else {
                run = 0
            }
        }
        if let cut { return cut }

        // A monologue with no pause: cut at its quietest chunk.
        guard count >= maxChunks else { return nil }
        let lower = min(firstSpeech + minForcedChunks, maxChunks - 1)
        let quietest = (lower..<maxChunks).min { probabilities[$0] < probabilities[$1] } ?? (maxChunks - 1)
        return quietest + 1
    }
}

/// One live stream through Canary: 16 kHz audio, scored by Silero chunk by
/// chunk, decoded a phrase at a time. The hypothesis only grows (until a
/// reset), as the app's segmentation expects; each phrase's words are spread
/// over the speech in its block, since Canary gives no word times.
public final class CanarySession: LiveSession {
    static let chunk = VadManager.chunkSize
    static let rate = Double(Resampler.outputRate)

    private let engine: CanaryEngine
    private let manager: CanaryManager
    private let vad: VadManager
    private var vadState: VadStreamState
    private let resampler: Resampler

    /// Audio not yet decoded or dropped; `pending[0]` is stream sample `pendingStart`.
    private var pending: [Float] = []
    private var pendingStart = 0
    /// Silero's speech probability for each whole chunk of `pending`.
    private var probabilities: [Float] = []
    private var finished = false
    private var tokens: [String] = []
    private var times: [Double] = []
    private var cleared = 0
    public private(set) var startTime = 0.0

    public init(engine: CanaryEngine, languages: LanguagePair, vad: VadManager, inputRate: Int) throws {
        self.engine = engine
        self.manager = try engine.manager(for: languages)
        self.vad = vad
        self.vadState = VadStreamState.initial()
        self.resampler = Resampler(inputRate: inputRate)
    }

    public func accept(_ samples: [Float]) {
        pending.append(contentsOf: resampler.process(samples))
    }

    public func inputFinished() {
        finished = true
    }

    public func decodeReady() async throws {
        let chunk = Self.chunk
        while (probabilities.count + 1) * chunk <= pending.count {
            let start = probabilities.count * chunk
            try await score(Array(pending[start..<(start + chunk)]))
        }
        // The last partial chunk once nothing more is coming (Silero pads it).
        if finished, pending.count > probabilities.count * chunk {
            try await score(Array(pending[(probabilities.count * chunk)...]))
        }
        while let cut = PhraseCutter.nextCut(probabilities, finished: finished) {
            let end = min(cut * chunk, pending.count)
            let block = probabilities[..<cut]
            if let first = block.firstIndex(where: { $0 >= PhraseCutter.speech }),
               let last = block.lastIndex(where: { $0 >= PhraseCutter.speech })
            {
                let text = RepetitionGuard.collapse(try await manager.transcribe(audio: Array(pending[..<end])))
                let from = Double(pendingStart + first * chunk) / Self.rate
                let to = Double(pendingStart + min((last + 1) * chunk, end)) / Self.rate
                append(text, from: from, to: to)
            }
            pending.removeFirst(end)
            probabilities.removeFirst(cut)
            pendingStart += end
        }
    }

    private func score(_ samples: [Float]) async throws {
        let result = try await vad.processStreamingChunk(samples, state: vadState)
        vadState = result.state
        probabilities.append(result.probability)
    }

    /// The phrase's words as tokens (" word"), evenly spread over `from...to`.
    private func append(_ text: String, from: Double, to: Double) {
        let words = text.split(whereSeparator: \.isWhitespace).map { " " + $0 }
        guard !words.isEmpty else { return }
        let step = words.count > 1 ? max(0, to - from) / Double(words.count) : 0
        for (index, word) in words.enumerated() {
            tokens.append(word)
            times.append(from + step * Double(index))
        }
    }

    public func reset() {
        cleared = tokens.count
        startTime = Double(pendingStart) / Self.rate
    }

    public func hypothesis() -> (tokens: [String], times: [Double]) {
        (Array(tokens[cleared...]), times[cleared...].map { max(0, $0 - startTime) })
    }

    public func close() async {}
}
