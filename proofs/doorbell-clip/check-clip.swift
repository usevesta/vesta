// Opens a clip with AVFoundation, the media stack behind QuickTime Player,
// Safari and iOS's WKWebView: says whether it is playable, its length and
// tracks, and saves the frames at the given seconds as PNG files.
//
//   swift check-clip.swift <clip.mp4> <out-prefix> <second> [<second>…]
import AVFoundation
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

let args = CommandLine.arguments
guard args.count >= 4 else {
    print("usage: check-clip.swift <clip.mp4> <out-prefix> <second>…")
    exit(2)
}
let url = URL(fileURLWithPath: args[1])
let prefix = args[2]
let seconds = args.dropFirst(3).compactMap(Double.init)

let asset = AVURLAsset(url: url)
let sem = DispatchSemaphore(value: 0)
Task {
    do {
        let (playable, duration, tracks) = try await asset.load(.isPlayable, .duration, .tracks)
        print("AVFoundation: playable=\(playable) duration=\(String(format: "%.3f", duration.seconds)) s tracks=\(tracks.count)")
        for t in tracks {
            let type = t.mediaType
            let (size, rate, formats) = try await t.load(.naturalSize, .nominalFrameRate, .formatDescriptions)
            let codecs = formats.map { CMFormatDescriptionGetMediaSubType($0) }.map { code -> String in
                let bytes = [24, 16, 8, 0].map { UInt8((code >> $0) & 0xff) }
                return String(bytes: bytes, encoding: .ascii) ?? "?"
            }
            print("AVFoundation: track \(type.rawValue) \(Int(size.width))x\(Int(size.height)) \(String(format: "%.2f", rate)) fps codec=\(codecs.joined(separator: ","))")
        }
        let gen = AVAssetImageGenerator(asset: asset)
        gen.requestedTimeToleranceBefore = .zero
        gen.requestedTimeToleranceAfter = .zero
        for s in seconds {
            let (image, actual) = try await gen.image(at: CMTime(seconds: s, preferredTimescale: 90000))
            let out = URL(fileURLWithPath: "\(prefix)-\(String(format: "%05.2f", s)).png")
            guard let dest = CGImageDestinationCreateWithURL(out as CFURL, UTType.png.identifier as CFString, 1, nil) else {
                throw NSError(domain: "png", code: 1)
            }
            CGImageDestinationAddImage(dest, image, nil)
            CGImageDestinationFinalize(dest)
            print("AVFoundation: frame at \(String(format: "%.3f", actual.seconds)) s -> \(out.lastPathComponent)")
        }
    } catch {
        print("AVFoundation: FAILED \(error)")
        exit(1)
    }
    sem.signal()
}
sem.wait()
