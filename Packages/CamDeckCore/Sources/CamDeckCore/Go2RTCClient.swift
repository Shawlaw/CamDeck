import Foundation

/// Shared async HTTP client for the local go2rtc engine (127.0.0.1:1984), used by both macOS and iOS apps.
struct Go2RTCClient: Sendable {
    let port: Int
    let rtspPort: Int

    init(port: Int = 1984, rtspPort: Int = 8554) {
        self.port = port
        self.rtspPort = rtspPort
    }

    var baseHTTP: String { "http://127.0.0.1:\(port)" }

    func rtspURL(for streamName: String) -> String {
        "rtsp://127.0.0.1:\(rtspPort)/\(streamName)"
    }

    func isReady() async -> Bool {
        guard let url = URL(string: "\(baseHTTP)/api") else { return false }
        var req = URLRequest(url: url, timeoutInterval: 0.8)
        req.httpMethod = "GET"
        do {
            let (_, resp) = try await URLSession.shared.data(for: req)
            return (resp as? HTTPURLResponse)?.statusCode == 200
        } catch {
            return false
        }
    }

    func listAccounts() async -> [String] {
        guard let url = URL(string: "\(baseHTTP)/api/xiaomi") else { return [] }
        guard let (data, resp) = try? await URLSession.shared.data(from: url),
              (resp as? HTTPURLResponse)?.statusCode == 200,
              let arr = try? JSONSerialization.jsonObject(with: data) as? [Any] else {
            return []
        }
        return arr.map { "\($0)" }
    }

    func fetchXiaomiSources(uid: String, region: String) async throws -> [[String: Any]] {
        guard var comps = URLComponents(string: "\(baseHTTP)/api/xiaomi") else { return [] }
        comps.queryItems = [
            URLQueryItem(name: "id", value: uid),
            URLQueryItem(name: "region", value: region),
        ]
        guard let url = comps.url else { return [] }
        let (data, resp) = try await URLSession.shared.data(from: url)
        guard (resp as? HTTPURLResponse)?.statusCode == 200,
              let root = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let sources = root["sources"] as? [[String: Any]] else {
            throw NSError(domain: "Go2RTC", code: (resp as? HTTPURLResponse)?.statusCode ?? -1, userInfo: [
                NSLocalizedDescriptionKey: "获取摄像机列表失败"
            ])
        }
        return sources
    }

    func fetchExistingStreams() async -> [String: [String]] {
        guard let url = URL(string: "\(baseHTTP)/api/streams") else { return [:] }
        var req = URLRequest(url: url, timeoutInterval: 3)
        req.httpMethod = "GET"
        guard let (data, resp) = try? await URLSession.shared.data(for: req),
              (resp as? HTTPURLResponse)?.statusCode == 200,
              let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return [:]
        }
        var out: [String: [String]] = [:]
        for (k, v) in root {
            if let obj = v as? [String: Any], let prods = obj["producers"] as? [[String: Any]] {
                out[k] = prods.compactMap { $0["url"] as? String }
            }
        }
        return out
    }

    @discardableResult
    func registerStream(name: String, src: String, replace: Bool = true) async -> Bool {
        if replace {
            await deleteStream(name: name)
        }
        guard var putComps = URLComponents(string: "\(baseHTTP)/api/streams") else { return false }
        putComps.queryItems = [
            URLQueryItem(name: "name", value: name),
            URLQueryItem(name: "src", value: src),
        ]
        guard let putURL = putComps.url else { return false }
        var req = URLRequest(url: putURL, timeoutInterval: 5)
        req.httpMethod = "PUT"
        do {
            let (_, resp) = try await URLSession.shared.data(for: req)
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            return (200..<300).contains(code)
        } catch {
            return false
        }
    }

    /// Register a transient playback stream (PATCH does not persist into go2rtc.yaml).
    @discardableResult
    func patchTransientStream(name: String, src: String) async -> Bool {
        guard var comps = URLComponents(string: "\(baseHTTP)/api/streams") else { return false }
        comps.queryItems = [
            URLQueryItem(name: "name", value: name),
            URLQueryItem(name: "src", value: src),
        ]
        guard let url = comps.url else { return false }
        var req = URLRequest(url: url, timeoutInterval: 6)
        req.httpMethod = "PATCH"
        do {
            let (_, resp) = try await URLSession.shared.data(for: req)
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            return (200..<300).contains(code)
        } catch {
            return false
        }
    }

    func deleteStream(name: String) async {
        guard !name.isEmpty, var comps = URLComponents(string: "\(baseHTTP)/api/streams") else { return }
        comps.queryItems = [URLQueryItem(name: "src", value: name)]
        guard let url = comps.url else { return }
        var req = URLRequest(url: url, timeoutInterval: 3)
        req.httpMethod = "DELETE"
        _ = try? await URLSession.shared.data(for: req)
    }

    @discardableResult
    func hotReloadAccount(uid: String, passToken: String) async -> Bool {
        guard let url = URL(string: "\(baseHTTP)/api/xiaomi") else { return false }
        var comps = URLComponents()
        comps.queryItems = [
            URLQueryItem(name: "userId", value: uid),
            URLQueryItem(name: "passToken", value: passToken),
        ]
        var req = URLRequest(url: url, timeoutInterval: 5)
        req.httpMethod = "POST"
        req.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        req.httpBody = comps.percentEncodedQuery?.data(using: .utf8)
        do {
            let (_, resp) = try await URLSession.shared.data(for: req)
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            return (200..<300).contains(code)
        } catch {
            return false
        }
    }

    @discardableResult
    func deleteAccount(uid: String) async -> Bool {
        guard var comps = URLComponents(string: "\(baseHTTP)/api/xiaomi") else { return false }
        comps.queryItems = [URLQueryItem(name: "id", value: uid)]
        guard let url = comps.url else { return false }
        var req = URLRequest(url: url, timeoutInterval: 5)
        req.httpMethod = "DELETE"
        do {
            let (_, resp) = try await URLSession.shared.data(for: req)
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            return (200..<300).contains(code)
        } catch {
            return false
        }
    }

    /// Fetch MicroSD card recording index from the camera via CS2 RDT Channel 1.
    func fetchSDTimeline(baseURL: String, timeout: TimeInterval = 24) async throws -> [SDTimelineSegment] {
        guard var comps = URLComponents(string: "\(baseHTTP)/api/xiaomi/timeline") else { return [] }
        comps.queryItems = [URLQueryItem(name: "src", value: baseURL)]
        guard let url = comps.url else { return [] }
        var req = URLRequest(url: url, timeoutInterval: timeout)
        req.httpMethod = "GET"
        let (data, resp) = try await URLSession.shared.data(for: req)
        let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
        guard code == 200 else {
            let msg = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "HTTP \(code)"
            throw NSError(domain: "Go2RTC.SD", code: code, userInfo: [NSLocalizedDescriptionKey: msg.isEmpty ? "HTTP \(code)" : msg])
        }
        guard let root = try JSONSerialization.jsonObject(with: data) as? [String: Any] else { return [] }
        let rawSegs = (root["segments"] as? [[String: Any]]) ?? []
        return rawSegs.compactMap { seg in
            guard let start = seg["start"] as? Int, start > 0 else { return nil }
            let dur: Int
            if let explicit = seg["duration"] as? Int, explicit > 0 {
                dur = explicit
            } else if let end = seg["end"] as? Int, end > start {
                dur = end - start
            } else {
                dur = 60
            }
            let typ = (seg["type"] as? Int) ?? 0
            return SDTimelineSegment(start: start, duration: dur, type: typ)
        }.sorted { $0.start < $1.start }
    }

    func fetchSDPlaybackStatus(did: String) async -> SDPlaybackStatus? {
        guard !did.isEmpty, var comps = URLComponents(string: "\(baseHTTP)/api/xiaomi/playback") else { return nil }
        comps.queryItems = [URLQueryItem(name: "did", value: did)]
        guard let url = comps.url else { return nil }
        var req = URLRequest(url: url, timeoutInterval: 1.5)
        req.httpMethod = "GET"
        guard let (data, resp) = try? await URLSession.shared.data(for: req),
              (resp as? HTTPURLResponse)?.statusCode == 200,
              let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return nil
        }
        return SDPlaybackStatus(
            did: did,
            active: (root["active"] as? Bool) ?? false,
            isPlayback: (root["is_playback"] as? Bool) ?? false,
            seeking: (root["seeking"] as? Bool) ?? false,
            timestamp: (root["ts"] as? Int) ?? 0,
            speed: (root["speed"] as? Int) ?? 1
        )
    }

    func buildDirectSDSourceURL(base: String, timestamp: Int, speed: Int) -> String {
        guard var comps = URLComponents(string: base) else { return base }
        var items = (comps.queryItems ?? []).filter { $0.name != "playback" && $0.name != "speed" && $0.name != "endtime" }
        items.append(URLQueryItem(name: "playback", value: String(timestamp)))
        items.append(URLQueryItem(name: "speed", value: String(max(1, speed))))
        comps.queryItems = items
        return comps.string ?? base
    }

    enum PTZCommandResult: Sendable {
        case ok
        case inactive
        case failed(String)
    }

    /// Send a local P2P PTZ motor command directly to the camera via go2rtc (`/api/xiaomi/ptz`).
    func sendPTZ(did: String, direction: String) async -> PTZCommandResult {
        guard !did.isEmpty, !direction.isEmpty,
              var comps = URLComponents(string: "\(baseHTTP)/api/xiaomi/ptz") else {
            return .failed("参数无效")
        }
        comps.queryItems = [
            URLQueryItem(name: "did", value: did),
            URLQueryItem(name: "dir", value: direction),
        ]
        guard let url = comps.url else { return .failed("地址无效") }
        var req = URLRequest(url: url, timeoutInterval: 2.5)
        req.httpMethod = "POST"
        do {
            let (data, resp) = try await URLSession.shared.data(for: req)
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            if code == 200 {
                return .ok
            }
            if code == 409 {
                return .inactive
            }
            let msg = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return .failed(msg.isEmpty ? "云台暂不可用" : msg)
        } catch {
            return .failed("云台控制失败")
        }
    }
}
