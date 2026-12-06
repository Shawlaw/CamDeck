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
    var baseName: String = ""
    var channel: String = ""
    var dualLens: Bool = false
    var lensRole: String = ""

    var isDoorbell: Bool {
        let m = model.lowercased()
        return m.contains(".cateye.") || m.contains(".lock.") || m.contains("doorbell")
    }

    var isFixedSecondaryLens: Bool {
        channel == "2" || lensRole == "fixed"
    }

    var supportsPTZ: Bool {
        !isDoorbell && !isFixedSecondaryLens
    }
}

enum CamDeckDualLens {
    static let knownModels: Set<String> = [
        "isa.camera.hlmax",
        "isa.camera.500dh",
        "isa.camera.cw300d",
        "isa.camera.cw501d",
        "xiaomi.camera.cw501d",
        "xiaomi.camera.cw5014",
        "xiaomi.camera.cw701",
        "xiaomi.camera.hl4g",
        "xiaomi.camera.501dh",
        "xiaomi.camera.72ac1",
        "xiaomi.camera.082ac1",
        "xiaomi.camera.082ae2",
        "xiaomi.camera.odc302",
        "xiaomi.camera.odg301",
        "xiaomi.camera.bw701a",
        "xiaomi.camera.qp2c",
        "xiaomi.camera.4dc304",
        "chuangmi.camera.72ac1",
        "chuangmi.camera.072ae2",
        "chuangmi.camera.068ac1",
        "chuangmi.camera.111ae1",
        "chuangmi.camera.111ac1",
        "chuangmi.camera.075ae1",
        "mxiang.camera.c500ch",
        "mxiang.camera.c500os",
        "xiaovv.camera.xvvc10",
    ]

    static func isDualLens(model: String, did: String = "", overrides: [String: Bool] = [:]) -> Bool {
        if !did.isEmpty, let ov = overrides[did] {
            return ov
        }
        let m = model.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if m.isEmpty || m.contains(".cateye.") || m.contains(".lock.") || m.contains("doorbell") {
            return false
        }
        return knownModels.contains(m) || m.contains("dual")
    }

    static func appendQueryParam(_ rawURL: String, name: String, value: String) -> String {
        guard var comps = URLComponents(string: rawURL) else { return rawURL }
        var items = (comps.queryItems ?? []).filter { $0.name != name }
        if !value.isEmpty {
            items.append(URLQueryItem(name: name, value: value))
        }
        comps.queryItems = items
        return comps.string ?? rawURL
    }

    static func expand(
        _ cameras: [CameraItem],
        overrides: [String: Bool] = [:],
        rtspPort: Int = 8554
    ) -> [CameraItem] {
        var out: [CameraItem] = []
        out.reserveCapacity(cameras.count + 4)
        for raw in cameras {
            if raw.channel == "2" || raw.id.hasSuffix("_ch2") { continue }
            var cleanBase = raw.baseName.isEmpty ? raw.name : raw.baseName
            if cleanBase.hasSuffix(" · 云台") && (raw.dualLens || raw.lensRole == "ptz") {
                cleanBase = String(cleanBase.dropLast(5))
            }
            let dual = !raw.did.isEmpty && isDualLens(model: raw.model, did: raw.did, overrides: overrides)
            var primary = raw
            primary.baseName = cleanBase
            primary.channel = ""
            primary.dualLens = dual
            primary.lensRole = dual ? "ptz" : ""
            primary.name = dual ? (cleanBase.isEmpty ? "云台" : "\(cleanBase) · 云台") : cleanBase
            out.append(primary)

            if dual {
                let ch2ID = "cam_\(raw.did)_ch2"
                var fixed = primary
                fixed = CameraItem(
                    id: ch2ID,
                    name: cleanBase.isEmpty ? "固定" : "\(cleanBase) · 固定",
                    did: raw.did,
                    model: raw.model,
                    localIP: raw.localIP,
                    online: raw.online,
                    baseURL: appendQueryParam(raw.baseURL, name: "channel", value: "2"),
                    subtype: raw.subtype,
                    rtspURL: "rtsp://127.0.0.1:\(rtspPort)/\(ch2ID)",
                    baseName: cleanBase,
                    channel: "2",
                    dualLens: true,
                    lensRole: "fixed"
                )
                out.append(fixed)
            }
        }
        return out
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
