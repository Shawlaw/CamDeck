import Combine
import Foundation

struct CameraItem: Identifiable, Hashable {
    let id: String          // stream_id, e.g. cam_1148766806
    var name: String
    let did: String
    let model: String
    let localIP: String
    var online: Bool
    let baseURL: String
    var subtype: String     // "hd" | "sd" | "auto"
    var rtspURL: String

    var isDoorbell: Bool {
        let m = model.lowercased()
        return m.contains(".cateye.") || m.contains(".lock.") || m.contains("doorbell")
    }
}

struct CloudEventItem: Identifiable, Hashable, Sendable {
    let fileID: String
    let createTime: Int64
    let day: String
    let timeStr: String
    let duration: Double
    let eventType: String
    let label: String
    let isAlarm: Bool
    let imgURL: String
    let clipURL: String

    var id: String { fileID }
}

struct SDTimelineSegment: Identifiable, Hashable, Sendable {
    let start: Int          // unix seconds
    let duration: Int       // seconds
    let type: Int           // 0 = continuous, 1 = motion, 2 = alarm/person

    var id: Int { start }
    var end: Int { start + max(1, duration) }
}

struct SDPlaybackStatus: Sendable {
    let did: String
    let active: Bool
    let isPlayback: Bool
    let seeking: Bool
    let timestamp: Int
    let speed: Int
}

@MainActor
final class TelemetryBus: ObservableObject {
    @Published var telemetry: [String: StreamTelemetry] = [:]
}

func camdeckBuildStreamURL(base: String, subtype: String) -> String {
    guard var comps = URLComponents(string: base) else { return base }
    var items = (comps.queryItems ?? []).filter { $0.name != "subtype" }
    // subtype=4 unlocks true native 4K (079ac1), 3K (069a01) & 2K (029a02) streams
    let wireSub = (subtype == "hd") ? "4" : subtype
    if wireSub != "auto" {
        items.append(URLQueryItem(name: "subtype", value: wireSub))
    }
    comps.queryItems = items
    return comps.string ?? base
}

func camdeckSanitizeName(_ s: String) -> String {
    let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "_-"))
    let cleaned = s.unicodeScalars.map { allowed.contains($0) || $0.value >= 0x4E00 ? Character($0) : "_" }
    let trimmed = String(cleaned).trimmingCharacters(in: CharacterSet(charactersIn: "_"))
    return trimmed.isEmpty ? "cam" : trimmed
}

func camdeckTimestampString() -> String {
    let f = DateFormatter()
    f.dateFormat = "yyyyMMdd_HHmmss"
    return f.string(from: Date())
}

func camdeckYamlQuote(_ s: String) -> String {
    if let data = try? JSONSerialization.data(withJSONObject: [s]),
       let arr = String(data: data, encoding: .utf8),
       arr.count >= 2 {
        return String(arr.dropFirst().dropLast())
    }
    let escaped = s
        .replacingOccurrences(of: "\\", with: "\\\\")
        .replacingOccurrences(of: "\"", with: "\\\"")
        .replacingOccurrences(of: "\n", with: "\\n")
        .replacingOccurrences(of: "\r", with: "\\r")
    return "\"\(escaped)\""
}
