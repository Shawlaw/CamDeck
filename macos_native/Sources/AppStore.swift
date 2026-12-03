import AVFoundation
import AppKit
import Combine
import Foundation

struct RecordingClip: Identifiable, Hashable {
    let id: String
    let name: String
    let url: URL
    let date: Date
    let sizeBytes: Int64
    let isCloud: Bool
    let tag: String
    var isAlarm: Bool = true
}

enum StageLayoutMode: String, CaseIterable, Identifiable {
    case grid4 = "grid-4"
    case heroLR = "hero-lr"
    case heroTB = "hero-tb"
    case single = "grid-1"
    case grid9 = "grid-9"

    var id: String { rawValue }

    var symbol: String {
        switch self {
        case .grid4: return "square.grid.2x2"
        case .heroLR: return "rectangle.split.2x1"
        case .heroTB: return "rectangle.split.1x2"
        case .single: return "rectangle"
        case .grid9: return "square.grid.3x3"
        }
    }

    var title: String {
        switch self {
        case .grid4: return "2×2 满屏"
        case .heroLR: return "3/4 左右"
        case .heroTB: return "3/4 上下"
        case .single: return "单屏"
        case .grid9: return "9 屏"
        }
    }
}

@MainActor
final class AppStore: ObservableObject {
    @Published var accounts: [String] = []
    @Published var selectedAccount: String = ""
    @Published var region: String = "cn"
    @Published var cameras: [CameraItem] = []
    @Published var activeStreams: [String] = []
    @Published var recordingStreams: Set<String> = []

    /// Isolated telemetry bus so per-camera FPS/status updates never trigger full-window SwiftUI diffs!
    let telemetryBus = TelemetryBus()

    @Published var layoutMode: StageLayoutMode = .grid4
    @Published var fitMode: VideoFitMode = .fill
    @Published var smartQuality: Bool = false
    @Published var showSidebar: Bool = true
    @Published var immersiveMode: Bool = false
    @Published var maximizedStream: String? = nil
    @Published var heroSplitRatio: CGFloat = 0.74

    // Playback (回看) drawer state — supports both Local MP4 & Xiaomi Cloud 24h events
    @Published var showPlaybackDrawer: Bool = false
    @Published var playbackSource: String = "local" // "local" | "cloud"
    @Published var playbackCameraID: String = ""
    @Published var clips: [RecordingClip] = []
    @Published var cloudClips: [RecordingClip] = []
    @Published var loadingCloudClips: Bool = false
    @Published var selectedClip: RecordingClip? = nil
    @Published var playbackPlayer: AVPlayer? = nil
    @Published var playbackRate: Float = 1.0

    // Status & modals
    @Published var engineReady: Bool = false
    @Published var toastMessage: String = ""
    @Published var showLoginSheet: Bool = false

    let projectDir: URL
    let go2rtcPort = 1984
    let rtspPort = 8554
    private var players: [String: RTSPStreamPlayer] = [:]
    private var qualityGen: [String: Int] = [:]
    private var spawnedGo2RTC: Process? = nil
    private var toastTask: Task<Void, Never>? = nil

    init() {
        // Resolve project root: check Info.plist ProjectRoot or fallback to cwd/parent
        if let rootStr = Bundle.main.object(forInfoDictionaryKey: "ImiProjectRoot") as? String,
           FileManager.default.fileExists(atPath: rootStr) {
            self.projectDir = URL(fileURLWithPath: rootStr)
        } else {
            self.projectDir = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        }
        loadPrefs()
        Task { await bootstrap() }
    }

    var configURL: URL { projectDir.appendingPathComponent("config.json") }
    var go2rtcYamlURL: URL { projectDir.appendingPathComponent("go2rtc.yaml") }
    var snapshotsDir: URL { projectDir.appendingPathComponent("snapshots") }
    var recordingsDir: URL { projectDir.appendingPathComponent("recordings") }

    func showToast(_ msg: String) {
        toastMessage = msg
        toastTask?.cancel()
        toastTask = Task {
            try? await Task.sleep(nanoseconds: 2_600_000_000)
            if !Task.isCancelled {
                self.toastMessage = ""
            }
        }
    }

    func player(for streamID: String) -> RTSPStreamPlayer {
        if let existing = players[streamID] {
            return existing
        }
        let p = RTSPStreamPlayer(label: streamID)
        p.setFitMode(fitMode)
        p.onTelemetry = { [weak self] t in
            Task { @MainActor [weak self] in
                self?.telemetryBus.telemetry[streamID] = t
            }
        }
        players[streamID] = p
        return p
    }

    // MARK: - Bootstrap & go2rtc

    func bootstrap() async {
        do {
            try await ensureGo2RTC()
            engineReady = true
            await loadAccounts()
            if !selectedAccount.isEmpty {
                await loadCameras()
            }
            refreshLocalClips()
        } catch {
            engineReady = false
            showToast("流引擎启动失败: \(error.localizedDescription)")
        }
    }

    private func ensureGo2RTC() async throws {
        if await isGo2RTCReady() { return }
        let binURL = projectDir.appendingPathComponent("bin/go2rtc")
        guard FileManager.default.fileExists(atPath: binURL.path) else {
            throw NSError(domain: "Go2RTC", code: -1, userInfo: [NSLocalizedDescriptionKey: "未找到 bin/go2rtc"])
        }
        let proc = Process()
        proc.executableURL = binURL
        proc.arguments = ["-config", go2rtcYamlURL.path]
        proc.currentDirectoryURL = projectDir
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        try proc.run()
        spawnedGo2RTC = proc

        for _ in 0..<30 {
            if await isGo2RTCReady() { return }
            try? await Task.sleep(nanoseconds: 200_000_000)
        }
        throw NSError(domain: "Go2RTC", code: -2, userInfo: [NSLocalizedDescriptionKey: "go2rtc 启动超时"])
    }

    private func isGo2RTCReady() async -> Bool {
        guard let url = URL(string: "http://127.0.0.1:\(go2rtcPort)/api") else { return false }
        var req = URLRequest(url: url, timeoutInterval: 1.5)
        req.httpMethod = "GET"
        do {
            let (_, resp) = try await URLSession.shared.data(for: req)
            return (resp as? HTTPURLResponse)?.statusCode == 200
        } catch {
            return false
        }
    }

    func loadAccounts() async {
        var uidSet = Set<String>()
        if let url = URL(string: "http://127.0.0.1:\(go2rtcPort)/api/xiaomi") {
            if let (data, resp) = try? await URLSession.shared.data(from: url),
               (resp as? HTTPURLResponse)?.statusCode == 200,
               let arr = try? JSONSerialization.jsonObject(with: data) as? [Any] {
                for item in arr { uidSet.insert("\(item)") }
            }
        }
        if let cfg = readConfigDict(), let accs = cfg["accounts"] as? [String: Any] {
            for k in accs.keys { uidSet.insert(k) }
        }
        let sorted = uidSet.sorted()
        accounts = sorted
        if selectedAccount.isEmpty || !sorted.contains(selectedAccount) {
            selectedAccount = sorted.first ?? ""
        }
    }

    func loadCameras() async {
        guard !selectedAccount.isEmpty else {
            cameras = []
            return
        }
        guard var comps = URLComponents(string: "http://127.0.0.1:\(go2rtcPort)/api/xiaomi") else { return }
        comps.queryItems = [
            URLQueryItem(name: "id", value: selectedAccount),
            URLQueryItem(name: "region", value: region),
        ]
        guard let url = comps.url else { return }

        do {
            let (data, resp) = try await URLSession.shared.data(from: url)
            guard (resp as? HTTPURLResponse)?.statusCode == 200,
                  let root = try JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let sources = root["sources"] as? [[String: Any]] else {
                showToast("获取摄像机列表失败")
                return
            }

            var loaded: [CameraItem] = []
            for (idx, src) in sources.enumerated() {
                let rawURL = src["url"] as? String ?? ""
                let name = (src["name"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "Camera \(idx + 1)"
                let uComps = URLComponents(string: rawURL)
                let qMap = Dictionary(uniqueKeysWithValues: (uComps?.queryItems ?? []).map { ($0.name, $0.value ?? "") })
                let did = qMap["did"] ?? ""
                let model = qMap["model"] ?? ""
                let ip = uComps?.host ?? ""
                let sid = did.isEmpty ? "cam_\(idx + 1)" : "cam_\(did)"
                loaded.append(CameraItem(
                    id: sid,
                    name: name,
                    did: did,
                    model: model,
                    localIP: ip,
                    online: true,
                    baseURL: rawURL,
                    subtype: "hd",
                    rtspURL: "rtsp://127.0.0.1:\(rtspPort)/\(sid)"
                ))
            }

            // Pick initial 4 streams and pre-configure Smart Quality (Main HD / Sub SD) BEFORE connecting!
            let targetInitial: [String]
            if !activeStreams.isEmpty {
                targetInitial = activeStreams.filter { id in loaded.contains(where: { $0.id == id }) }
            } else {
                let saved = savedActiveStreams().filter { id in loaded.contains(where: { $0.id == id }) }
                targetInitial = saved.isEmpty ? Array(loaded.prefix(4).map(\.id)) : saved
            }

            let existingStreams = await fetchExistingGo2RTCStreams()
            for i in loaded.indices {
                let sid = loaded[i].id
                var desired = "hd"
                if smartQuality, let pos = targetInitial.firstIndex(of: sid) {
                    if (layoutMode == .heroLR || layoutMode == .heroTB) && pos > 0 {
                        desired = "sd"
                    } else if layoutMode != .single && targetInitial.count >= 4 && pos > 0 {
                        desired = "sd"
                    }
                }
                loaded[i].subtype = desired
                let regURL = buildStreamURL(base: loaded[i].baseURL, subtype: desired)
                if existingStreams[sid] != [regURL] {
                    await registerGo2RTCStream(name: sid, src: regURL)
                }
            }

            cameras = loaded
            if activeStreams.isEmpty {
                activeStreams = targetInitial
                for sid in activeStreams {
                    startStream(sid)
                }
            }
            savePrefs()
        } catch {
            showToast("加载设备出错: \(error.localizedDescription)")
        }
    }

    private func buildStreamURL(base: String, subtype: String) -> String {
        guard var comps = URLComponents(string: base) else { return base }
        var items = (comps.queryItems ?? []).filter { $0.name != "subtype" }
        // subtype=4 unlocks true native 4K (079ac1 3840x2160), 3K (069a01 2960x1666) & 2K (029a02 2304x1296)!
        let wireSub = (subtype == "hd") ? "4" : subtype
        if wireSub != "auto" {
            items.append(URLQueryItem(name: "subtype", value: wireSub))
        }
        comps.queryItems = items
        return comps.string ?? base
    }

    private func fetchExistingGo2RTCStreams() async -> [String: [String]] {
        guard let url = URL(string: "http://127.0.0.1:\(go2rtcPort)/api/streams") else { return [:] }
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
    private func registerGo2RTCStream(name: String, src: String) async -> Bool {
        if var delComps = URLComponents(string: "http://127.0.0.1:\(go2rtcPort)/api/streams") {
            delComps.queryItems = [URLQueryItem(name: "src", value: name)]
            if let delURL = delComps.url {
                var delReq = URLRequest(url: delURL, timeoutInterval: 5)
                delReq.httpMethod = "DELETE"
                _ = try? await URLSession.shared.data(for: delReq)
            }
        }
        guard var putComps = URLComponents(string: "http://127.0.0.1:\(go2rtcPort)/api/streams") else { return false }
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

    // MARK: - Stream Control

    func startStream(_ sid: String) {
        guard let cam = cameras.first(where: { $0.id == sid }) else { return }
        let p = player(for: sid)
        p.setFitMode(fitMode)
        p.start(url: cam.rtspURL)
    }

    func stopStream(_ sid: String) {
        let wasRec = recordingStreams.remove(sid) != nil
        let p = players.removeValue(forKey: sid)
        telemetryBus.telemetry.removeValue(forKey: sid)
        if let p {
            if wasRec {
                p.stopRecording { _ in
                    p.stop()
                }
            } else {
                p.stop()
            }
        }
    }

    func toggleCamera(_ sid: String) {
        if let idx = activeStreams.firstIndex(of: sid) {
            activeStreams.remove(at: idx)
            stopStream(sid)
            if maximizedStream == sid { maximizedStream = nil }
        } else {
            if layoutMode == .single, let first = activeStreams.first {
                activeStreams.removeAll()
                stopStream(first)
            }
            activeStreams.append(sid)
            startStream(sid)
        }
        savePrefs()
    }

    func promoteToPrimary(_ sid: String) {
        guard let idx = activeStreams.firstIndex(of: sid), idx > 0 else { return }
        let old = activeStreams[0]
        activeStreams[0] = sid
        activeStreams[idx] = old
        savePrefs()
        if smartQuality {
            Task {
                await switchQuality(sid, to: "hd", notify: false)
                await switchQuality(old, to: "sd", notify: false)
            }
        }
        if let cam = cameras.first(where: { $0.id == sid }) {
            showToast("主屏已切换为 \(cam.name)")
        }
    }

    func toggleMaximize(_ sid: String) {
        maximizedStream = (maximizedStream == sid) ? nil : sid
    }

    func setFitMode(_ mode: VideoFitMode) {
        fitMode = mode
        for p in players.values {
            p.setFitMode(mode)
        }
        savePrefs()
    }

    func cycleFitMode() {
        let all = VideoFitMode.allCases
        let nextIdx = ((all.firstIndex(of: fitMode) ?? 0) + 1) % all.count
        setFitMode(all[nextIdx])
    }

    func setLayout(_ mode: StageLayoutMode) {
        layoutMode = mode
        maximizedStream = nil
        savePrefs()
    }

    func toggleSmartQuality() {
        smartQuality.toggle()
        savePrefs()
        showToast(smartQuality ? "智能省流已开启：主屏 HD / 副屏 SD" : "已切换为全路高清 HD")
        Task {
            for (idx, sid) in activeStreams.enumerated() {
                let desired = smartQuality ? (idx == 0 ? "hd" : "sd") : "hd"
                if let cam = cameras.first(where: { $0.id == sid }), cam.subtype != desired {
                    await switchQuality(sid, to: desired, notify: false)
                }
            }
        }
    }

    func switchQuality(_ sid: String, to subtype: String, notify: Bool = true) async {
        guard let camIdx = cameras.firstIndex(where: { $0.id == sid }) else { return }
        let gen = (qualityGen[sid] ?? 0) + 1
        qualityGen[sid] = gen
        let prev = cameras[camIdx].subtype
        let base = cameras[camIdx].baseURL

        let ok = await registerGo2RTCStream(name: sid, src: buildStreamURL(base: base, subtype: subtype))
        guard qualityGen[sid] == gen else { return }
        if ok {
            cameras[camIdx].subtype = subtype
            startStream(sid)
            if notify {
                showToast("\(cameras[camIdx].name) 已切换为 \(subtype == "auto" ? "默认" : subtype.uppercased())")
            }
        } else {
            _ = await registerGo2RTCStream(name: sid, src: buildStreamURL(base: base, subtype: prev))
            if notify { showToast("切换画质失败") }
        }
    }

    func reconnect(_ sid: String) {
        startStream(sid)
        showToast("正在重连...")
    }

    // MARK: - Snapshot & Zero-CPU Recording

    func takeSnapshot(_ sid: String) async {
        guard let cam = cameras.first(where: { $0.id == sid }),
              let p = players[sid] else {
            showToast("抓拍失败：画面未就绪")
            return
        }
        let cgImg: CGImage? = await Task.detached(priority: .userInitiated) {
            p.captureLatestFrameCGImage()
        }.value
        guard let cgImg else {
            showToast("抓拍失败：请等待画面出帧")
            return
        }
        let rep = NSBitmapImageRep(cgImage: cgImg)
        guard let jpgData = rep.representation(using: .jpeg, properties: [.compressionFactor: 0.92]) else {
            showToast("抓拍失败：JPEG 编码失败")
            return
        }
        do {
            try FileManager.default.createDirectory(at: snapshotsDir, withIntermediateDirectories: true)
            let outURL = uniqueFileURL(in: snapshotsDir, stem: "\(sanitizeName(cam.name))_\(timestampString())", ext: "jpg")
            try jpgData.write(to: outURL, options: .atomic)
            showToast("截图已保存: \(outURL.lastPathComponent)")
        } catch {
            showToast("抓拍失败: \(error.localizedDescription)")
        }
    }

    func toggleRecording(_ sid: String) {
        guard let cam = cameras.first(where: { $0.id == sid }) else { return }
        let p = player(for: sid)
        if recordingStreams.contains(sid) {
            recordingStreams.remove(sid)
            p.stopRecording { [weak self] savedURL in
                Task { @MainActor [weak self] in
                    if let savedURL {
                        self?.showToast("录像已保存: \(savedURL.lastPathComponent)")
                        self?.refreshLocalClips()
                    } else {
                        self?.showToast("录像已停止")
                    }
                }
            }
        } else {
            try? FileManager.default.createDirectory(at: recordingsDir, withIntermediateDirectories: true)
            let outURL = uniqueFileURL(in: recordingsDir, stem: "\(sanitizeName(cam.name))_\(timestampString())", ext: "mp4")
            let fname = outURL.lastPathComponent
            if p.startRecording(to: outURL) {
                recordingStreams.insert(sid)
                showToast("开始零转码无损录像: \(fname)")
            } else {
                showToast("请等待画面出帧后再录像")
            }
        }
    }

    // MARK: - Playback (回看)

    func refreshLocalClips() {
        var found: [RecordingClip] = []
        let fm = FileManager.default
        if let items = try? fm.contentsOfDirectory(at: recordingsDir, includingPropertiesForKeys: [.contentModificationDateKey, .fileSizeKey], options: [.skipsHiddenFiles]) {
            for u in items {
                let ext = u.pathExtension.lowercased()
                guard ["mp4", "mov", "m4v", "mkv"].contains(ext) else { continue }
                let vals = try? u.resourceValues(forKeys: [.contentModificationDateKey, .fileSizeKey])
                found.append(RecordingClip(
                    id: u.path,
                    name: u.lastPathComponent,
                    url: u,
                    date: vals?.contentModificationDate ?? Date(),
                    sizeBytes: Int64(vals?.fileSize ?? 0),
                    isCloud: false,
                    tag: "本地录像"
                ))
            }
        }
        clips = found.sorted { $0.date > $1.date }
    }

    func playClip(_ clip: RecordingClip) {
        if clip.isCloud {
            Task { await playCloudClip(clip) }
            return
        }
        selectedClip = clip
        let avp = AVPlayer(url: clip.url)
        avp.automaticallyWaitsToMinimizeStalling = false
        playbackPlayer = avp
        avp.play()
        avp.rate = playbackRate
    }

    func fetchCloudEvents(for sid: String? = nil) async {
        let targetID = sid ?? (playbackCameraID.isEmpty ? (activeStreams.first ?? cameras.first?.id ?? "") : playbackCameraID)
        guard let cam = cameras.first(where: { $0.id == targetID }), !cam.did.isEmpty else {
            cloudClips = []
            return
        }
        playbackCameraID = cam.id
        loadingCloudClips = true
        defer { loadingCloudClips = false }

        let scriptPath = projectDir.appendingPathComponent("micloud.py").path
        let cfgPath = configURL.path
        let did = cam.did
        let model = cam.model
        let camName = cam.name
        let reg = region
        let uid = selectedAccount

        let output: String? = await Task.detached(priority: .userInitiated) {
            let proc = Process()
            proc.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            var args = ["python3", scriptPath, "--cloud-events", cfgPath, reg, did, model]
            if !uid.isEmpty { args.append(contentsOf: ["--uid", uid]) }
            proc.arguments = args
            let pipe = Pipe()
            proc.standardOutput = pipe
            proc.standardError = FileHandle.nullDevice
            do {
                try proc.run()
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                proc.waitUntilExit()
                return String(data: data, encoding: .utf8)
            } catch {
                return nil
            }
        }.value

        guard let output,
              let data = output.data(using: .utf8),
              let arr = try? JSONSerialization.jsonObject(with: data) as? [[String: Any]] else {
            cloudClips = []
            return
        }

        var loaded: [RecordingClip] = []
        for item in arr {
            guard let fileId = item["fileId"] as? String, !fileId.isEmpty else { continue }
            let ms = item["createTimeMs"] as? Double ?? Double(item["createTimeMs"] as? Int ?? 0)
            let dt = Date(timeIntervalSince1970: ms / 1000.0)
            let etype = (item["eventType"] as? String) ?? "云端事件"
            let dur = item["durationSec"] as? Int ?? 0
            let isAlarm = (item["isAlarm"] as? Bool) ?? true
            let fakeURL = URL(string: "camdeck-cloud://\(did)/\(model)/\(fileId)") ?? URL(fileURLWithPath: "/tmp/\(fileId).m3u8")
            loaded.append(RecordingClip(
                id: "cloud_\(fileId)",
                name: "\(camName) · \(etype)\(dur > 0 ? " (\(dur)s)" : "")",
                url: fakeURL,
                date: dt,
                sizeBytes: Int64(dur),
                isCloud: true,
                tag: fileId,
                isAlarm: isAlarm
            ))
        }
        cloudClips = loaded.sorted { $0.date > $1.date }
    }

    private var cloudHLSProxy: LocalCloudHLSProxy?

    private func playCloudClip(_ clip: RecordingClip) async {
        guard let cam = cameras.first(where: { $0.id == playbackCameraID }) ?? cameras.first else { return }
        let scriptPath = projectDir.appendingPathComponent("micloud.py").path
        let cfgPath = configURL.path
        let did = cam.did
        let model = cam.model
        let fileId = clip.tag
        let isAlarm = clip.isAlarm
        let reg = region
        let uid = selectedAccount

        showToast("正在加载云端回看...")
        let m3u8Text: String? = await Task.detached(priority: .userInitiated) {
            let proc = Process()
            proc.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            var args = ["python3", scriptPath, "--cloud-m3u8", cfgPath, reg, did, model, fileId, "--is-alarm", isAlarm ? "true" : "false"]
            if !uid.isEmpty { args.append(contentsOf: ["--uid", uid]) }
            proc.arguments = args
            let pipe = Pipe()
            proc.standardOutput = pipe
            proc.standardError = FileHandle.nullDevice
            do {
                try proc.run()
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                proc.waitUntilExit()
                return String(data: data, encoding: .utf8)
            } catch {
                return nil
            }
        }.value

        guard let m3u8Text, m3u8Text.contains("#EXTM3U") else {
            showToast("云端回看片段暂不可用（需开通小米云存储）")
            return
        }
        cloudHLSProxy?.stop()
        cloudHLSProxy = LocalCloudHLSProxy(m3u8Text: m3u8Text)
        guard let playURL = cloudHLSProxy?.playlistURL else {
            showToast("无法启动本地回看代理")
            return
        }
        selectedClip = clip
        let avp = AVPlayer(url: playURL)
        avp.automaticallyWaitsToMinimizeStalling = false
        playbackPlayer = avp
        avp.play()
        avp.rate = playbackRate
    }

    func setPlaybackRate(_ rate: Float) {
        playbackRate = rate
        if let avp = playbackPlayer, avp.timeControlStatus == .playing {
            avp.rate = rate
        }
    }

    func closeClipPlayer() {
        playbackPlayer?.pause()
        playbackPlayer = nil
        selectedClip = nil
        cloudHLSProxy?.stop()
        cloudHLSProxy = nil
    }

    func openFolder(_ dir: URL) {
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        NSWorkspace.shared.open(dir)
    }

    // MARK: - Token Login

    func saveTokenAccount(uid: String, passToken: String) async {
        let trimmedUID = uid.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedTok = passToken.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedUID.isEmpty, !trimmedTok.isEmpty else {
            showToast("请填写 User ID 和 passToken")
            return
        }
        var cfg = readConfigDict() ?? ["accounts": [:], "region": region]
        var accs = (cfg["accounts"] as? [String: Any]) ?? [:]
        accs[trimmedUID] = ["userId": trimmedUID, "passToken": trimmedTok, "updated_at": Date().timeIntervalSince1970]
        cfg["accounts"] = accs
        cfg["region"] = region
        writeConfigDict(cfg)

        // Hot-reload token directly into running go2rtc (works for both spawned and external engines!)
        var hotReloaded = false
        if await isGo2RTCReady(),
           let url = URL(string: "http://127.0.0.1:\(go2rtcPort)/api/xiaomi") {
            var comps = URLComponents()
            comps.queryItems = [
                URLQueryItem(name: "userId", value: trimmedUID),
                URLQueryItem(name: "passToken", value: trimmedTok),
            ]
            var req = URLRequest(url: url, timeoutInterval: 5)
            req.httpMethod = "POST"
            req.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
            req.httpBody = comps.percentEncodedQuery?.data(using: .utf8)
            if let (_, resp) = try? await URLSession.shared.data(for: req),
               let code = (resp as? HTTPURLResponse)?.statusCode,
               (200..<300).contains(code) {
                hotReloaded = true
            }
        }

        if !hotReloaded {
            var yaml = "api:\n  listen: \"127.0.0.1:\(go2rtcPort)\"\nrtsp:\n  listen: \"127.0.0.1:\(rtspPort)\"\nlog:\n  level: info\nxiaomi:\n"
            for (k, v) in accs {
                if let d = v as? [String: Any], let pt = d["passToken"] as? String {
                    yaml += "  \(yamlQuote(k)): \(yamlQuote(pt))\n"
                }
            }
            yaml += "streams: {}\n"
            if let data = yaml.data(using: .utf8) {
                let tmpURL = go2rtcYamlURL.deletingLastPathComponent().appendingPathComponent(".\(go2rtcYamlURL.lastPathComponent).\(ProcessInfo.processInfo.processIdentifier).\(UUID().uuidString).tmp")
                if FileManager.default.createFile(atPath: tmpURL.path, contents: data, attributes: [.posixPermissions: 0o600]) {
                    if FileManager.default.fileExists(atPath: go2rtcYamlURL.path) {
                        _ = try? FileManager.default.replaceItemAt(go2rtcYamlURL, withItemAt: tmpURL)
                    } else {
                        try? FileManager.default.moveItem(at: tmpURL, to: go2rtcYamlURL)
                    }
                    try? FileManager.default.removeItem(at: tmpURL)
                }
            }

            if let p = spawnedGo2RTC, p.isRunning {
                p.terminate()
                p.waitUntilExit()
                spawnedGo2RTC = nil
            }
            await bootstrap()
        }
        selectedAccount = trimmedUID
        await loadAccounts()
        await loadCameras()
        showLoginSheet = false
    }

    // MARK: - Prefs & Cleanup

    private func yamlQuote(_ s: String) -> String {
        let escaped = s
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
            .replacingOccurrences(of: "\r", with: "\\r")
            .replacingOccurrences(of: "\n", with: "\\n")
        return "\"\(escaped)\""
    }

    private func uniqueFileURL(in dir: URL, stem: String, ext: String) -> URL {
        let fm = FileManager.default
        var candidate = dir.appendingPathComponent("\(stem).\(ext)")
        var idx = 1
        while fm.fileExists(atPath: candidate.path) {
            candidate = dir.appendingPathComponent("\(stem)_\(idx).\(ext)")
            idx += 1
        }
        return candidate
    }

    private func readConfigDict() -> [String: Any]? {
        guard let data = try? Data(contentsOf: configURL),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        return obj
    }

    private func writeConfigDict(_ dict: [String: Any]) {
        if let data = try? JSONSerialization.data(withJSONObject: dict, options: [.prettyPrinted]) {
            try? data.write(to: configURL, options: .atomic)
            try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: configURL.path)
        }
    }

    private func savedActiveStreams() -> [String] {
        guard let cfg = readConfigDict(),
              let prefs = cfg["swift_prefs"] as? [String: Any],
              let list = prefs["active_streams"] as? [String] else { return [] }
        return list
    }

    private func loadPrefs() {
        guard let cfg = readConfigDict() else { return }
        if let reg = cfg["region"] as? String, !reg.isEmpty { region = reg }
        if let prefs = cfg["swift_prefs"] as? [String: Any] {
            if let lm = prefs["layout"] as? String, let m = StageLayoutMode(rawValue: lm) { layoutMode = m }
            if let fm = prefs["fit_mode"] as? String, let m = VideoFitMode(rawValue: fm) { fitMode = m }
            if let sq = prefs["smart_quality"] as? Bool { smartQuality = sq }
        }
    }

    private func savePrefs() {
        var cfg = readConfigDict() ?? ["accounts": [:], "region": region]
        cfg["region"] = region
        cfg["swift_prefs"] = [
            "layout": layoutMode.rawValue,
            "fit_mode": fitMode.rawValue,
            "smart_quality": smartQuality,
            "active_streams": activeStreams,
        ]
        writeConfigDict(cfg)
    }

    func shutdown() {
        savePrefs()
        cloudHLSProxy?.stop()
        cloudHLSProxy = nil
        // Finalize any active recordings cleanly before exiting so MP4 moov atoms are written.
        let recIDs = recordingStreams
        recordingStreams.removeAll()
        if !recIDs.isEmpty {
            let grp = DispatchGroup()
            for sid in recIDs {
                if let p = players[sid] {
                    grp.enter()
                    p.stopRecording { _ in grp.leave() }
                }
            }
            _ = grp.wait(timeout: .now() + 2.5)
        }
        for p in players.values { p.stop() }
        players.removeAll()
        if let proc = spawnedGo2RTC, proc.isRunning {
            proc.terminate()
        }
        spawnedGo2RTC = nil
    }

    private func sanitizeName(_ s: String) -> String {
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "_-"))
        let cleaned = s.unicodeScalars.map { allowed.contains($0) || $0.value >= 0x4E00 ? Character($0) : "_" }
        return String(cleaned).trimmingCharacters(in: CharacterSet(charactersIn: "_"))
    }

    private func timestampString() -> String {
        let f = DateFormatter()
        f.dateFormat = "yyyyMMdd_HHmmss"
        return f.string(from: Date())
    }
}
