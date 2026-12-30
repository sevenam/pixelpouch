import AVFoundation
let dir = CommandLine.arguments[1]
let files = ["turned", "unturned", "turned-long", "short", "red-blue", "up", "phone"]
func t(_ s: Double) -> CMTime { CMTime(value: Int64((s * 1e6).rounded()), timescale: 1_000_000) }
var n = 0
func start(_ f: String, _ a: Double, _ b: Double, _ preset: String, _ how: String) -> () -> Void {
    let asset = AVURLAsset(url: URL(fileURLWithPath: "\(dir)/\(f).mp4"))
    n += 1
    let to = URL(fileURLWithPath: NSTemporaryDirectory() + "out\(n).mp4")
    try? FileManager.default.removeItem(at: to)
    let e = AVAssetExportSession(asset: asset, presetName: preset)!
    e.outputFileType = .mp4
    e.outputURL = to
    e.shouldOptimizeForNetworkUse = !how.contains("noopt")
    e.timeRange = CMTimeRange(start: t(a), duration: t(b - a))
    if how.contains("comp") {
        let c = AVMutableVideoComposition(propertiesOf: asset)
        if how.contains("30") { c.frameDuration = CMTime(value: 1, timescale: 30) }
        e.videoComposition = c
    }
    let sem = DispatchSemaphore(value: 0)
    e.exportAsynchronously { sem.signal() }
    return {
        if sem.wait(timeout: .now() + 20) == .timedOut { print("TIMEOUT \(f)"); return }
        var r = "ok"
        if e.status != .completed {
            let x = e.error! as NSError
            let u = x.userInfo[NSUnderlyingErrorKey] as? NSError
            r = "FAIL \(x.domain) \(x.code) \(x.localizedDescription) | \(x.localizedFailureReason ?? "-") | under \(u.map { "\($0.domain) \($0.code)" } ?? "-")"
        } else {
            let o = AVURLAsset(url: to); let v = o.tracks(withMediaType: .video)[0]
            r += " len \(o.duration.seconds) size \(v.naturalSize) tr \(v.preferredTransform.b)"
        }
        print("\(f) \(a)-\(b) \(preset.replacingOccurrences(of: "AVAssetExportPreset", with: "")) \(how): \(r)")
        fflush(stdout)
    }
}
func run(_ f: String, _ a: Double, _ b: Double, _ p: String = AVAssetExportPresetHighestQuality, _ how: String = "plain") { start(f, a, b, p, how)() }
print("== the failing one, 5 times"); for _ in 0..<5 { run("turned", 0.125, 0.375) }
print("== files"); for f in files { run(f, 0.125, 0.375); run(f, 0, 0.5) }
print("== longer"); for f in ["turned-long", "red-blue", "up", "phone"] { run(f, 0.5, 1.5) }
print("== ranges"); for (a, b) in [(0.0, 0.25), (0.1, 0.4), (0.1, 0.3), (0.125, 0.5), (0.125, 0.45), (0.2, 0.4), (0.0, 0.375)] { run("turned", a, b); run("red-blue", a, b) }
print("== ways"); for h in ["noopt", "comp", "comp30"] { for f in ["turned", "red-blue", "phone"] { run(f, 0.125, 0.375, AVAssetExportPresetHighestQuality, h) } }
for p in [AVAssetExportPresetMediumQuality, AVAssetExportPreset1280x720, AVAssetExportPresetHEVCHighestQuality] { run("turned", 0.125, 0.375, p) }
print("== at the same time")
for _ in 0..<4 { let a = [start("turned", 0.125, 0.375, AVAssetExportPresetHighestQuality, "par"), start("red-blue", 0.5, 1.5, AVAssetExportPresetHighestQuality, "par"), start("phone", 0.5, 3.5, AVAssetExportPresetHighestQuality, "par")]; a.forEach { $0() } }
