import AVFoundation
import Combine
import Foundation
import Network
import Photos
import SwiftUI
import UIKit

struct RecordingClip: Identifiable, Hashable {
    let id: String
    let name: String
    let url: URL
    let date: Date
    let sizeBytes: Int64
}

enum IOSLayoutMode: String, CaseIterable, Identifiable {
    case grid4 = "grid-4"
    case stack2 = "stack-2"
    case single = "grid-1"
    case hero = "hero"

    var id: String { rawValue }

    var symbol: String {
        switch self {
        case .grid4: return "square.grid.2x2"
        case .stack2: return "rectangle.split.1x2"
        case .single: return "rectangle"
        case .hero: return "rectangle.split.2x1"
        }
    }

    var title: String {
        switch self {
        case .grid4: return "四宫格"
        case .stack2: return "双屏"
        case .single: return "单屏"
        case .hero: return "主副屏"
        }
    }
}

@MainActor
final class IOSAppStore: ObservableObject {
    @Published var accounts: [String] = []
    @Published var selectedAccount: String = ""
    @Published var region: String = "cn"
    @Published var cameras: [CameraItem] = []
    @Published var activeStreams: [String] = []
    @Published var pausedStreams: Set<String> = []
    @Published var recordingStreams: Set<String> = []
    @Published var unmutedStream: String? = nil
    @Published var soundEnabled: Bool = false

    let telemetryBus = TelemetryBus()

    @Published var layoutMode: IOSLayoutMode = .grid4
    @Published var fitMode: VideoFitMode = .fill
    @Published var smartQuality: Bool = true
    @Published var maximizedStream: String? = nil
    @Published var showHUD: Bool = true

    @Published var showPlaybackSheet: Bool = false
    @Published var showCloudEventsSheet: Bool = false
    @Published var cloudEventsCamera: CameraItem? = nil
    @Published var cloudEvents: [CloudEventItem] = []
    @Published var cloudEventDays: [String] = []
    @Published var cloudEventsLoading: Bool = false
    @Published var cloudEventsError: String = ""
    @Published var showInlineTimeline: Bool = true
    @Published var showPTZJoystick: Bool = false
    @Published var clips: [RecordingClip] = []
    @Published var selectedClip: RecordingClip? = nil
    @Published var playbackPlayer: AVPlayer? = nil
    @Published var playbackRate: Float = 1.0

    // Inline bottom-bar MicroSD playback state (scrubs the active camera tile directly)
    @Published var inlineSDCameraID: String = ""
    @Published var inlineSDSegments: [SDTimelineSegment] = []
    @Published var inlineSDDays: [String] = []
    @Published var inlineSDSelectedDay: String = ""
    @Published var inlineSDLoading: Bool = false
    @Published var inlineSDError: String = ""
    @Published var inlineSDPlaying: [String: Bool] = [:]
    @Published var inlineSDCurrentTS: [String: Int] = [:]
    @Published var inlineSDSpeed: [String: Int] = [:]

    // MicroSD card timeline playback state (powered by embedded libgo2rtc.a)
    @Published var sdCameraID: String = ""
    @Published var sdSegments: [SDTimelineSegment] = []
    @Published var sdDays: [String] = []
    @Published var sdSelectedDay: String = ""
    @Published var sdLoadingTimeline: Bool = false
    @Published var sdTimelineStartedAt: Double = 0
    @Published var sdError: String = ""
    @Published var sdPlaying: Bool = false
    @Published var sdPaused: Bool = false
    @Published var sdSpeed: Int = 1
    @Published var sdCurrentTS: Int = 0
    @Published var sdTelemetry = StreamTelemetry(connected: false, statusText: "选择时间点开始回看", isError: false)

    @Published var engineReady: Bool = false
    @Published var bootLoading: Bool = true
    @Published var bootProgress: Int = 12
    @Published var bootStageText: String = "正在启动…"
    @Published var bootPhaseStartedAt: Double = CFAbsoluteTimeGetCurrent()
    @Published var toastMessage: String = ""
    @Published var showLoginSheet: Bool = false
    @Published var showCameraPicker: Bool = false

    // Official Xiaomi Web + QR long-polling login state
    @Published var qrLoginLoading: Bool = false
    @Published var qrImage: UIImage? = nil
    @Published var qrLoginURL: URL? = nil
    @Published var qrStatusText: String = ""
    @Published var qrErrorText: String = ""
    @Published var showXiaomiWebAuth: Bool = false
    private var qrPollTask: Task<Void, Never>? = nil

    let go2rtcPort = 1984
    let rtspPort = 8554
    let go2rtc = Go2RTCClient(port: 1984, rtspPort: 8554)
    let sdPlayer = RTSPStreamPlayer(label: "ios_sd_playback")
    private var sdActiveStreamName: String = ""
    private var sdSeekGen: Int = 0
    private var sdPollTask: Task<Void, Never>? = nil
    private var sdTimelineCache: [String: (segments: [SDTimelineSegment], days: [String])] = [:]
    private var inlineSDStreamNames: [String: String] = [:]
    private var inlineSDSeekGen: [String: Int] = [:]
    private var inlineSDPollTasks: [String: Task<Void, Never>] = [:]
    private var players: [String: RTSPStreamPlayer] = [:]
    private var qualityGen: [String: Int] = [:]
    private var streamAudioEnabled: [String: Bool] = [:]
    private var autoPausedByMaximize: Set<String> = []
    private var autoPausedByLayout: Set<String> = []
    private var autoPausedBySheet: Set<String> = []
    private var thermalThrottled: Bool = false
    private var thermalObserver: NSObjectProtocol? = nil
    private var ptzPending: [String: String] = [:]
    private var ptzBusy: Set<String> = []
    private var toastTask: Task<Void, Never>? = nil
    private var engineStarted = false
    private var pathMonitor: NWPathMonitor? = nil
    private var lastNetworkKind: String? = nil
    private var networkSwitchTask: Task<Void, Never>? = nil

    var anyPlaying: Bool {
        activeStreams.contains { !pausedStreams.contains($0) }
    }

    func isPaused(_ sid: String) -> Bool {
        pausedStreams.contains(sid)
    }

    func isMuted(_ sid: String) -> Bool {
        unmutedStream != sid || pausedStreams.contains(sid)
    }

    private func syncAudioPlayers() {
        let sheetPlaying = sdPlaying && !sdPaused
        for (sid, p) in players {
            let muteThis = sheetPlaying || unmutedStream != sid || pausedStreams.contains(sid)
            p.setMuted(muteThis)
        }
        sdPlayer.setMuted(!sheetPlaying || !soundEnabled)
    }

    func toggleMute(_ sid: String) {
        let prevUnmuted = unmutedStream
        if unmutedStream == sid && !pausedStreams.contains(sid) {
            unmutedStream = nil
            soundEnabled = false
            showToast("已静音")
        } else {
            unmutedStream = sid
            soundEnabled = true
            if pausedStreams.contains(sid) {
                playStream(sid)
            }
            showToast("已开启声音")
        }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        syncAudioPlayers()
        savePrefs()
        // Dynamically enable audio=1 on the single unmuted camera and drop audio=0 on muted ones
        // to eliminate continuous wasted Opus/PCMA UDP traffic & ChaCha20 work on muted streams.
        Task {
            if let prev = prevUnmuted, prev != unmutedStream {
                await syncStreamConfigIfNeeded(prev)
            }
            if let cur = unmutedStream {
                await syncStreamConfigIfNeeded(cur)
            }
        }
    }

    var docsDir: URL {
        FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
    }
    var privateSupportDir: URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        let dir = base.appendingPathComponent("CamDeck", isDirectory: true)
        if !FileManager.default.fileExists(atPath: dir.path) {
            try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            var rv = URLResourceValues()
            rv.isExcludedFromBackup = true
            var mutableDir = dir
            try? mutableDir.setResourceValues(rv)
        }
        return dir
    }
    var configURL: URL { privateSupportDir.appendingPathComponent("config.json") }
    var go2rtcYamlURL: URL { privateSupportDir.appendingPathComponent("go2rtc.yaml") }
    var snapshotsDir: URL { docsDir.appendingPathComponent("snapshots") }
    var recordingsDir: URL { docsDir.appendingPathComponent("recordings") }

    init() {
        migrateLegacyCredentialsIfNeeded()
        loadPrefs()
        startThermalMonitorIfNeeded()
        Task { await bootstrap() }
    }

    private func startThermalMonitorIfNeeded() {
        guard thermalObserver == nil else { return }
        let curState = ProcessInfo.processInfo.thermalState
        thermalThrottled = (curState == .serious || curState == .critical)
        thermalObserver = NotificationCenter.default.addObserver(
            forName: ProcessInfo.thermalStateDidChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                let state = ProcessInfo.processInfo.thermalState
                let hot = (state == .serious || state == .critical)
                guard hot != self.thermalThrottled else { return }
                self.thermalThrottled = hot
                if hot && self.smartQuality {
                    self.showToast("机身偏热，已自动切至省流降温")
                }
                await self.syncQualitiesForCurrentLayout()
            }
        }
    }

    private func migrateLegacyCredentialsIfNeeded() {
        let fm = FileManager.default
        for name in ["config.json", "go2rtc.yaml"] {
            let legacy = docsDir.appendingPathComponent(name)
            let dest = privateSupportDir.appendingPathComponent(name)
            if fm.fileExists(atPath: legacy.path) {
                if !fm.fileExists(atPath: dest.path) {
                    try? fm.moveItem(at: legacy, to: dest)
                } else {
                    try? fm.removeItem(at: legacy)
                }
            }
        }
    }

    func showToast(_ msg: String) {
        toastMessage = msg
        toastTask?.cancel()
        toastTask = Task {
            try? await Task.sleep(nanoseconds: 2_400_000_000)
            if !Task.isCancelled {
                self.toastMessage = ""
            }
        }
    }

    func player(for streamID: String) -> RTSPStreamPlayer {
        if let existing = players[streamID] { return existing }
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

    // MARK: - Embedded go2rtc v1.10.0 Engine Lifecycle

    private func updateBootStage(_ pct: Int, _ stage: String) {
        bootProgress = max(bootProgress, min(100, pct))
        bootStageText = stage
        bootPhaseStartedAt = CFAbsoluteTimeGetCurrent()
    }

    func bootstrap() async {
        bootLoading = true
        bootProgress = 12
        bootStageText = "正在启动…"
        bootPhaseStartedAt = CFAbsoluteTimeGetCurrent()
        defer { bootLoading = false }

        syncYamlFromConfigIfNeeded()
        startEmbeddedEngineIfNeeded()
        for _ in 0..<40 {
            if await isGo2RTCReady() {
                engineReady = true
                break
            }
            try? await Task.sleep(nanoseconds: 150_000_000)
        }
        guard engineReady else {
            showToast("启动超时，请重新打开")
            return
        }
        updateBootStage(48, "正在登录…")
        await loadAccounts()
        if !selectedAccount.isEmpty {
            updateBootStage(70, "正在加载设备…")
            await loadCameras()
        } else {
            showLoginSheet = true
        }
        updateBootStage(100, "加载完成")
        refreshLocalClips()
        startNetworkMonitorIfNeeded()
    }

    private func startNetworkMonitorIfNeeded() {
        guard pathMonitor == nil else { return }
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] path in
            guard path.status == .satisfied else { return }
            let kind: String
            if path.usesInterfaceType(.wifi) {
                kind = "wifi"
            } else if path.usesInterfaceType(.cellular) {
                kind = "cellular"
            } else {
                kind = "other"
            }
            Task { @MainActor [weak self] in
                guard let self else { return }
                guard let prev = self.lastNetworkKind else {
                    self.lastNetworkKind = kind
                    return
                }
                guard prev != kind else { return }
                self.lastNetworkKind = kind
                self.networkSwitchTask?.cancel()
                self.networkSwitchTask = Task { @MainActor [weak self] in
                    try? await Task.sleep(nanoseconds: 500_000_000)
                    guard let self, !Task.isCancelled else { return }
                    if self.cameras.isEmpty && !self.selectedAccount.isEmpty && self.engineReady {
                        await self.loadCameras()
                    }
                    let playing = self.activeStreams.filter { !self.pausedStreams.contains($0) }
                    guard !playing.isEmpty else { return }
                    self.showToast(kind == "cellular" ? "已切至移动网络，正在重连…" : "网络已切换，正在重连…")
                    for sid in playing {
                        self.startStream(sid)
                    }
                }
            }
        }
        monitor.start(queue: DispatchQueue(label: "com.camdeck.netmon", qos: .utility))
        pathMonitor = monitor
    }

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

    private func syncYamlFromConfigIfNeeded() {
        let fm = FileManager.default
        if let cfg = readConfigDict(), let accs = cfg["accounts"] as? [String: Any], !accs.isEmpty {
            // Omit `streams: {}` so go2rtc's YAML patcher never hits invalid flow-map syntax.
            var yaml = "api:\n  listen: \"127.0.0.1:\(go2rtcPort)\"\nrtsp:\n  listen: \"127.0.0.1:\(rtspPort)\"\nlog:\n  level: error\nxiaomi:\n"
            for (k, v) in accs {
                if let d = v as? [String: Any], let pt = d["passToken"] as? String, !pt.isEmpty {
                    yaml += "  \(yamlQuote(k)): \(yamlQuote(pt))\n"
                }
            }
            if let data = yaml.data(using: .utf8) {
                try? data.write(to: go2rtcYamlURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            }
        } else if !fm.fileExists(atPath: go2rtcYamlURL.path) {
            let emptyYaml = "api:\n  listen: \"127.0.0.1:\(go2rtcPort)\"\nrtsp:\n  listen: \"127.0.0.1:\(rtspPort)\"\nlog:\n  level: error\n"
            if let data = emptyYaml.data(using: .utf8) {
                try? data.write(to: go2rtcYamlURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            }
        }
    }

    private func startEmbeddedEngineIfNeeded() {
        guard !engineStarted else { return }
        engineStarted = true
        let yamlPath = go2rtcYamlURL.path
        DispatchQueue.global(qos: .userInitiated).async {
            yamlPath.withCString { cstr in
                _ = Go2RTCStart(UnsafeMutablePointer(mutating: cstr))
            }
        }
    }

    private func isGo2RTCReady() async -> Bool {
        guard let url = URL(string: "http://127.0.0.1:\(go2rtcPort)/api") else { return false }
        var req = URLRequest(url: url, timeoutInterval: 1.2)
        req.httpMethod = "GET"
        do {
            let (_, resp) = try await URLSession.shared.data(for: req)
            return (resp as? HTTPURLResponse)?.statusCode == 200
        } catch {
            return false
        }
    }

    private var recoveringListeners = false

    func handleScenePhase(_ phase: ScenePhase) {
        switch phase {
        case .background:
            autoPausedByMaximize.removeAll()
            autoPausedByLayout.removeAll()
            autoPausedBySheet.removeAll()
            for sid in activeStreams where !pausedStreams.contains(sid) {
                pauseStream(sid)
            }
            if sdPlaying {
                Task { await stopSDPlayback() }
            }
        case .active:
            guard !recoveringListeners else { return }
            recoveringListeners = true
            Task { [weak self] in
                guard let self else { return }
                defer { self.recoveringListeners = false }
                // Always verify BOTH HTTP (:1984) and RTSP (:8554) listeners on foreground return
                // because iOS can reclaim the RTSP listener even while an HTTP keep-alive probe succeeds.
                let rc: Int32 = await Task.detached(priority: .userInitiated) {
                    Go2RTCEnsureListeners()
                }.value
                if rc == 0 {
                    for _ in 0..<20 {
                        if await self.isGo2RTCReady() {
                            self.engineReady = true
                            return
                        }
                        try? await Task.sleep(nanoseconds: 100_000_000)
                    }
                }
                self.engineReady = false
            }
        default:
            break
        }
    }

    // MARK: - Accounts & Cameras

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
                showToast("获取摄像机列表失败，请检查账号或网络")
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
                    subtype: "sd",
                    rtspURL: "rtsp://127.0.0.1:\(rtspPort)/\(sid)",
                    baseName: name
                ))
            }
            loaded = CamDeckDualLens.expand(loaded, rtspPort: rtspPort)

            // Pick up to 4 online non-doorbell cameras for the live wall; doorbells open recorded clips on tap.
            let liveOnly = loaded.filter { !$0.isDoorbell }
            let saved = savedActiveStreams().filter { id in liveOnly.contains(where: { $0.id == id }) }
            let defaultPick: [String]
            if !activeStreams.isEmpty {
                defaultPick = activeStreams.filter { id in liveOnly.contains(where: { $0.id == id }) }
            } else if !saved.isEmpty {
                defaultPick = saved
            } else {
                let camsOnly = liveOnly.filter { $0.model.contains("camera") }
                let sourceList = camsOnly.isEmpty ? liveOnly : camsOnly
                defaultPick = Array(sourceList.prefix(4).map(\.id))
            }

            let existingStreams = await fetchExistingGo2RTCStreams()
            if bootLoading {
                updateBootStage(86, "正在加载画面…")
            }
            let primaryPick = defaultPick.first
            for i in loaded.indices {
                let sid = loaded[i].id
                let desired: String
                if !smartQuality {
                    desired = "hd"
                } else if thermalThrottled {
                    desired = "sd"
                } else if layoutMode == .grid4 && UIDevice.current.userInterfaceIdiom == .phone {
                    desired = "sd"
                } else if sid == primaryPick {
                    desired = "hd"
                } else {
                    desired = "sd"
                }
                let wantAudio = soundEnabled && (unmutedStream == sid)
                loaded[i].subtype = desired
                streamAudioEnabled[sid] = wantAudio
                let regURL = buildStreamURL(base: loaded[i].baseURL, subtype: desired, audio: wantAudio)
                if existingStreams[sid] != [regURL] {
                    await registerGo2RTCStream(name: sid, src: regURL)
                }
            }

            cameras = loaded
            if activeStreams.isEmpty {
                activeStreams = defaultPick
                pausedStreams = Set(defaultPick)
                for sid in activeStreams {
                    telemetryBus.telemetry[sid] = StreamTelemetry(connected: false, statusText: "点击播放", isError: false)
                }
            }
            savePrefs()
            let focusID = inlineFocusCameraID
            if showInlineTimeline && !focusID.isEmpty {
                Task { await ensureInlineSDTimeline(for: focusID) }
            }
        } catch {
            showToast("加载设备失败: \(error.localizedDescription)")
        }
    }

    private func buildStreamURL(base: String, subtype: String, audio: Bool = false) -> String {
        guard var comps = URLComponents(string: base) else { return base }
        var items = (comps.queryItems ?? []).filter { $0.name != "subtype" && $0.name != "audio" }
        let wireSub = (subtype == "hd") ? "4" : subtype
        if wireSub != "auto" {
            items.append(URLQueryItem(name: "subtype", value: wireSub))
        }
        items.append(URLQueryItem(name: "audio", value: audio ? "1" : "0"))
        comps.queryItems = items
        return comps.string ?? base
    }

    func desiredQuality(for sid: String) -> String {
        guard smartQuality else { return "hd" }
        if maximizedStream == sid || layoutMode == .single {
            return "hd"
        }
        if thermalThrottled {
            return "sd"
        }
        if layoutMode == .grid4 && UIDevice.current.userInterfaceIdiom == .phone {
            return "sd"
        }
        return (activeStreams.first == sid) ? "hd" : "sd"
    }

    func visibleStreamIDs() -> Set<String> {
        if let maxID = maximizedStream, activeStreams.contains(maxID) {
            return [maxID]
        }
        switch layoutMode {
        case .single:
            return Set(activeStreams.prefix(1))
        case .stack2:
            return Set(activeStreams.prefix(2))
        case .hero, .grid4:
            return Set(activeStreams.prefix(4))
        }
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
        // Use in-memory PATCH instead of PUT to avoid disk YAML rewrites and guarantee 200 OK.
        guard var patchComps = URLComponents(string: "http://127.0.0.1:\(go2rtcPort)/api/streams") else { return false }
        patchComps.queryItems = [
            URLQueryItem(name: "name", value: name),
            URLQueryItem(name: "src", value: src),
        ]
        guard let patchURL = patchComps.url else { return false }
        var req = URLRequest(url: patchURL, timeoutInterval: 5)
        req.httpMethod = "PATCH"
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
        cleanupInlineSDState(for: sid)
        pausedStreams.remove(sid)
        telemetryBus.telemetry[sid] = StreamTelemetry(
            connected: false,
            statusText: "连接中",
            isError: false,
            progress: 12,
            stageText: "连接中…",
            phaseStartedAt: CFAbsoluteTimeGetCurrent()
        )
        let p = player(for: sid)
        p.setFitMode(fitMode)
        if soundEnabled && (unmutedStream == nil || unmutedStream == sid || maximizedStream == sid || activeStreams.first == sid) {
            unmutedStream = sid
        }
        syncAudioPlayers()
        p.start(url: cam.rtspURL)
    }

    func stopStream(_ sid: String) {
        if recordingStreams.contains(sid) {
            finishRecording(sid, notifyEmpty: false)
        }
        cleanupInlineSDState(for: sid)
        players[sid]?.stop()
        players.removeValue(forKey: sid)
        telemetryBus.telemetry.removeValue(forKey: sid)
        if unmutedStream == sid {
            unmutedStream = soundEnabled ? activeStreams.first(where: { $0 != sid && !pausedStreams.contains($0) }) : nil
        }
        syncAudioPlayers()
    }

    func pauseStream(_ sid: String) {
        guard activeStreams.contains(sid), !pausedStreams.contains(sid) else { return }
        if recordingStreams.contains(sid) {
            finishRecording(sid, notifyEmpty: false)
        }
        cleanupInlineSDState(for: sid)
        pausedStreams.insert(sid)
        players[sid]?.stop()
        telemetryBus.telemetry[sid] = StreamTelemetry(connected: false, statusText: "已暂停", isError: false)
        if unmutedStream == sid {
            unmutedStream = soundEnabled ? activeStreams.first(where: { !pausedStreams.contains($0) }) : nil
        }
        syncAudioPlayers()
    }

    func playStream(_ sid: String) {
        guard cameras.contains(where: { $0.id == sid }) else { return }
        if !activeStreams.contains(sid) {
            activeStreams.append(sid)
        }
        pausedStreams.remove(sid)
        startStream(sid)
        savePrefs()
    }

    func toggleStreamPause(_ sid: String) {
        if pausedStreams.contains(sid) {
            playStream(sid)
        } else {
            pauseStream(sid)
        }
    }

    func toggleAllPlayback() {
        guard !activeStreams.isEmpty else { return }
        let visible = visibleStreamIDs()
        if anyPlaying {
            autoPausedByLayout.removeAll()
            autoPausedByMaximize.removeAll()
            for sid in activeStreams {
                pauseStream(sid)
            }
            showToast("全部已暂停")
        } else {
            for sid in activeStreams where visible.contains(sid) {
                playStream(sid)
            }
            showToast("已开始播放")
        }
    }

    func promotePrimary(_ sid: String, notify: Bool = true) {
        guard let cam = cameras.first(where: { $0.id == sid }) else { return }
        if let idx = activeStreams.firstIndex(of: sid) {
            if idx == 0 { return }
            let oldPrimary = activeStreams[0]
            activeStreams[0] = sid
            activeStreams[idx] = oldPrimary
        } else {
            if layoutMode == .single, let first = activeStreams.first {
                activeStreams.removeAll()
                stopStream(first)
                pausedStreams.remove(first)
            }
            activeStreams.insert(sid, at: 0)
            pausedStreams.insert(sid)
            telemetryBus.telemetry[sid] = StreamTelemetry(connected: false, statusText: "点击播放", isError: false)
        }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        if soundEnabled && !pausedStreams.contains(sid) {
            unmutedStream = sid
        }
        syncAudioPlayers()
        savePrefs()
        Task { await syncQualitiesForCurrentLayout() }
        if showInlineTimeline {
            Task { await ensureInlineSDTimeline(for: sid) }
        }
        if notify {
            showToast("已将「\(cam.name)」设为主屏")
        }
    }

    func toggleCamera(_ sid: String) {
        if let cam = cameras.first(where: { $0.id == sid }), cam.isDoorbell {
            openCloudEvents(for: cam)
            return
        }
        if let idx = activeStreams.firstIndex(of: sid) {
            activeStreams.remove(at: idx)
            pausedStreams.remove(sid)
            stopStream(sid)
            if maximizedStream == sid { maximizedStream = nil }
        } else {
            if layoutMode == .single, let first = activeStreams.first {
                activeStreams.removeAll()
                pausedStreams.remove(first)
                stopStream(first)
            }
            activeStreams.append(sid)
            pausedStreams.insert(sid)
            telemetryBus.telemetry[sid] = StreamTelemetry(connected: false, statusText: "点击播放", isError: false)
        }
        savePrefs()
        Task { await syncQualitiesForCurrentLayout() }
    }

    func removeCamera(_ sid: String) {
        guard let idx = activeStreams.firstIndex(of: sid) else { return }
        activeStreams.remove(at: idx)
        pausedStreams.remove(sid)
        stopStream(sid)
        if maximizedStream == sid { maximizedStream = nil }
        savePrefs()
    }

    func toggleMaximize(_ sid: String) {
        if maximizedStream == sid {
            maximizedStream = nil
            let visible = visibleStreamIDs()
            let toResume = autoPausedByMaximize
            autoPausedByMaximize.removeAll()
            for other in toResume where visible.contains(other) && pausedStreams.contains(other) {
                playStream(other)
            }
        } else {
            maximizedStream = sid
            // Pause invisible background tiles while maximized so only 1 VideoToolbox decoder runs (saves major heat).
            for other in activeStreams where other != sid && !pausedStreams.contains(other) {
                autoPausedByMaximize.insert(other)
                pauseStream(other)
            }
        }
        let focusID = inlineFocusCameraID
        if soundEnabled && !focusID.isEmpty && !pausedStreams.contains(focusID) {
            unmutedStream = focusID
        }
        syncAudioPlayers()
        let shouldLoadTimeline = showInlineTimeline && !focusID.isEmpty
        Task {
            // Upgrade the maximized stream FIRST before querying SD timeline so the timeline
            // reuses the active MISS session instead of racing for a second CS2 slot.
            await syncQualitiesForCurrentLayout()
            if shouldLoadTimeline {
                await ensureInlineSDTimeline(for: focusID)
            }
        }
    }

    func cycleFitMode() {
        let all = VideoFitMode.allCases
        let nextIdx = ((all.firstIndex(of: fitMode) ?? 0) + 1) % all.count
        fitMode = all[nextIdx]
        for p in players.values { p.setFitMode(fitMode) }
        savePrefs()
        showToast("画面模式：\(fitMode.label)")
    }

    func setLayout(_ mode: IOSLayoutMode) {
        let prevMax = maximizedStream
        layoutMode = mode
        maximizedStream = nil
        let visible = visibleStreamIDs()
        // Pause ANY stream no longer visible in the new layout (e.g. tiles 3 & 4 in .stack2, tiles 2..4 in .single)
        for sid in activeStreams where !visible.contains(sid) && !pausedStreams.contains(sid) {
            autoPausedByLayout.insert(sid)
            pauseStream(sid)
        }
        // Resume streams that became visible again after leaving maximize or a narrower layout
        var candidates = autoPausedByLayout
        if prevMax != nil {
            candidates.formUnion(autoPausedByMaximize)
            autoPausedByMaximize.removeAll()
        }
        for sid in candidates where visible.contains(sid) && pausedStreams.contains(sid) {
            autoPausedByLayout.remove(sid)
            playStream(sid)
        }
        savePrefs()
        Task { await syncQualitiesForCurrentLayout() }
    }

    func pauseLiveForModalSheet() {
        for sid in activeStreams where !pausedStreams.contains(sid) {
            autoPausedBySheet.insert(sid)
            pauseStream(sid)
        }
    }

    func resumeLiveAfterModalSheet() {
        guard !showCloudEventsSheet && !showPlaybackSheet else { return }
        let visible = visibleStreamIDs()
        let toResume = autoPausedBySheet
        autoPausedBySheet.removeAll()
        for sid in toResume where visible.contains(sid) && pausedStreams.contains(sid) {
            playStream(sid)
        }
    }

    func setSmartQuality(_ enabled: Bool) {
        guard smartQuality != enabled else { return }
        smartQuality = enabled
        savePrefs()
        Task { await syncQualitiesForCurrentLayout() }
        showToast(enabled ? "已开启智能省流（更省电不发烫）" : "已关闭智能省流（全部高清）")
    }

    func syncQualitiesForCurrentLayout() async {
        // Prioritize the maximized/focused camera first so fullscreen upgrades start immediately.
        var ordered = activeStreams
        if let maxID = maximizedStream, let idx = ordered.firstIndex(of: maxID), idx > 0 {
            ordered.remove(at: idx)
            ordered.insert(maxID, at: 0)
        }
        for sid in ordered {
            let wantSub = desiredQuality(for: sid)
            let wantAudio = soundEnabled && (unmutedStream == sid)
            await syncStreamConfig(sid, subtype: wantSub, audio: wantAudio, notify: false)
        }
    }

    func syncStreamConfigIfNeeded(_ sid: String) async {
        guard let cam = cameras.first(where: { $0.id == sid }) else { return }
        let wantAudio = soundEnabled && (unmutedStream == sid)
        await syncStreamConfig(sid, subtype: cam.subtype, audio: wantAudio, notify: false)
    }

    func switchQuality(_ sid: String, to subtype: String, notify: Bool = true) async {
        let wantAudio = soundEnabled && (unmutedStream == sid)
        await syncStreamConfig(sid, subtype: subtype, audio: wantAudio, notify: notify)
    }

    private func syncStreamConfig(_ sid: String, subtype: String, audio: Bool, notify: Bool) async {
        guard let camIdx = cameras.firstIndex(where: { $0.id == sid }) else { return }
        let curAudio = streamAudioEnabled[sid] ?? false
        let wasPlaying = !pausedStreams.contains(sid)
        let playerNeedsAudioReconnect = audio && wasPlaying && (players[sid]?.hasActiveAudioTrack == false)
        if cameras[camIdx].subtype == subtype && curAudio == audio && !playerNeedsAudioReconnect {
            if notify {
                showToast("\(cameras[camIdx].name) · 已是 \(subtype.uppercased())")
            }
            return
        }
        let gen = (qualityGen[sid] ?? 0) + 1
        qualityGen[sid] = gen
        let base = cameras[camIdx].baseURL

        // Release the old CS2 session cleanly (keeping the last frame visible on screen)
        // before re-registering & dialing the new quality so Xiaomi cameras never hit slot collision.
        if wasPlaying, let existing = players[sid] {
            existing.stop(keepLastFrame: true)
            try? await Task.sleep(nanoseconds: 140_000_000)
            guard qualityGen[sid] == gen else { return }
        }

        let ok = await registerGo2RTCStream(name: sid, src: buildStreamURL(base: base, subtype: subtype, audio: audio))
        guard qualityGen[sid] == gen else { return }
        if ok {
            cameras[camIdx].subtype = subtype
            streamAudioEnabled[sid] = audio
            if !pausedStreams.contains(sid) {
                let p = player(for: sid)
                p.setFitMode(fitMode)
                p.setMuted(!audio)
                p.start(url: cameras[camIdx].rtspURL, keepLastFrame: true)
            }
            if notify {
                showToast("\(cameras[camIdx].name) · \(subtype.uppercased())")
            }
        } else if wasPlaying && !pausedStreams.contains(sid) {
            // Fallback: restore playback on previous stream if PATCH ever failed transiently.
            let p = player(for: sid)
            p.setFitMode(fitMode)
            p.start(url: cameras[camIdx].rtspURL, keepLastFrame: true)
        }
    }

    func reconnect(_ sid: String) {
        startStream(sid)
        showToast("正在重连…")
    }

    // MARK: - Snapshot to Photos & Zero-CPU Recording

    func takeSnapshot(_ sid: String) async {
        guard let p = players[sid] else {
            showToast("画面还没加载好")
            return
        }
        let camName = cameras.first(where: { $0.id == sid })?.name ?? sid
        let cgImg: CGImage? = await Task.detached(priority: .userInitiated) {
            p.captureLatestFrameCGImage()
        }.value
        guard let cgImg else {
            showToast("画面还没加载好")
            return
        }
        let image = UIImage(cgImage: cgImg)

        // 1. Always save locally to Documents/snapshots/ (visible in iOS Files app)
        var localSaved = false
        try? FileManager.default.createDirectory(at: snapshotsDir, withIntermediateDirectories: true)
        let localURL = uniqueFileURL(in: snapshotsDir, stem: "\(sanitizeName(camName))_\(timestampString())", ext: "jpg")
        if let jpg = image.jpegData(compressionQuality: 0.92) {
            do {
                try jpg.write(to: localURL, options: .atomic)
                localSaved = true
            } catch {
                localSaved = false
            }
        }

        // 2. Also save to iOS Photos Library
        let status = await PHPhotoLibrary.requestAuthorization(for: .addOnly)
        if status == .authorized || status == .limited {
            do {
                let saveFromFile = localSaved
                try await PHPhotoLibrary.shared().performChanges {
                    if saveFromFile {
                        PHAssetChangeRequest.creationRequestForAssetFromImage(atFileURL: localURL)
                    } else {
                        PHAssetChangeRequest.creationRequestForAsset(from: image)
                    }
                }
                showToast("截图已保存到相册")
            } catch {
                showToast(localSaved ? "截图已保存，但未能写入相册" : "保存相册失败：\(error.localizedDescription)")
            }
        } else {
            showToast(localSaved ? "截图已保存到「文件」，未开启相册权限" : "请在系统设置允许访问相册")
        }
    }

    private func finishRecording(_ sid: String, notifyEmpty: Bool = true) {
        guard recordingStreams.contains(sid), let p = players[sid] else { return }
        recordingStreams.remove(sid)
        var bgTaskID: UIBackgroundTaskIdentifier = .invalid
        bgTaskID = UIApplication.shared.beginBackgroundTask(withName: "CamDeckFinalizeRecording") {
            if bgTaskID != .invalid {
                UIApplication.shared.endBackgroundTask(bgTaskID)
                bgTaskID = .invalid
            }
        }
        p.stopRecording { [weak self] savedURL in
            Task { @MainActor [weak self] in
                defer {
                    if bgTaskID != .invalid {
                        UIApplication.shared.endBackgroundTask(bgTaskID)
                        bgTaskID = .invalid
                    }
                }
                guard let self else { return }
                guard let savedURL else {
                    if notifyEmpty {
                        self.showToast("录像失败，请稍后重试")
                    }
                    return
                }
                self.refreshLocalClips()
                let status = await PHPhotoLibrary.requestAuthorization(for: .addOnly)
                if status == .authorized || status == .limited {
                    do {
                        try await PHPhotoLibrary.shared().performChanges {
                            PHAssetChangeRequest.creationRequestForAssetFromVideo(atFileURL: savedURL)
                        }
                        self.showToast("录像已保存到相册")
                    } catch {
                        self.showToast("录像已保存，但未能写入相册")
                    }
                } else {
                    self.showToast("录像已保存到本地，未开启相册权限")
                }
            }
        }
    }

    func toggleRecording(_ sid: String) {
        guard let cam = cameras.first(where: { $0.id == sid }) else { return }
        let p = player(for: sid)
        if recordingStreams.contains(sid) {
            finishRecording(sid, notifyEmpty: true)
        } else {
            try? FileManager.default.createDirectory(at: recordingsDir, withIntermediateDirectories: true)
            let outURL = uniqueFileURL(in: recordingsDir, stem: "\(sanitizeName(cam.name))_\(timestampString())", ext: "mp4")
            if p.startRecording(to: outURL) {
                recordingStreams.insert(sid)
                showToast("开始录像")
            } else {
                showToast("请等画面出来后再录像")
            }
        }
    }

    func refreshLocalClips() {
        var found: [RecordingClip] = []
        let fm = FileManager.default
        if let items = try? fm.contentsOfDirectory(at: recordingsDir, includingPropertiesForKeys: [.contentModificationDateKey, .fileSizeKey], options: [.skipsHiddenFiles]) {
            for u in items where ["mp4", "mov"].contains(u.pathExtension.lowercased()) {
                let vals = try? u.resourceValues(forKeys: [.contentModificationDateKey, .fileSizeKey])
                found.append(RecordingClip(
                    id: u.path,
                    name: u.lastPathComponent,
                    url: u,
                    date: vals?.contentModificationDate ?? Date(),
                    sizeBytes: Int64(vals?.fileSize ?? 0)
                ))
            }
        }
        clips = found.sorted { $0.date > $1.date }
    }

    func playClip(_ clip: RecordingClip) {
        selectedClip = clip
        let avp = AVPlayer(url: clip.url)
        avp.automaticallyWaitsToMinimizeStalling = false
        playbackPlayer = avp
        avp.play()
        avp.rate = playbackRate
    }

    func closeClipPlayer() {
        playbackPlayer?.pause()
        playbackPlayer = nil
        selectedClip = nil
    }

    // MARK: - MicroSD Card Timeline Playback (Embedded libgo2rtc.a)

    private static let sdDayFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "yyyy-MM-dd"
        f.locale = Locale(identifier: "en_US_POSIX")
        return f
    }()

    func openSDPlaybackIfNeeded() async {
        let targetSID: String
        if !sdCameraID.isEmpty && cameras.contains(where: { $0.id == sdCameraID }) {
            targetSID = sdCameraID
        } else if let firstActive = activeStreams.first, cameras.contains(where: { $0.id == firstActive }) {
            targetSID = firstActive
        } else {
            targetSID = cameras.first?.id ?? ""
        }
        guard !targetSID.isEmpty else { return }
        if sdCameraID != targetSID || sdSegments.isEmpty {
            await loadSDTimeline(for: targetSID)
        }
    }

    func loadSDTimeline(for sid: String) async {
        await stopSDPlayback()
        sdCameraID = sid
        sdSegments = []
        sdDays = []
        sdSelectedDay = ""
        sdError = ""
        sdCurrentTS = 0
        guard let cam = cameras.first(where: { $0.id == sid }), !cam.baseURL.isEmpty else {
            sdError = "暂无法连接该摄像机"
            return
        }
        sdLoadingTimeline = true
        sdTimelineStartedAt = CFAbsoluteTimeGetCurrent()
        defer { sdLoadingTimeline = false }
        do {
            let segs = try await go2rtc.fetchSDTimeline(baseURL: cam.baseURL, timeout: 24)
            guard sdCameraID == sid else { return }
            sdSegments = segs
            var seenDays = Set<String>()
            for seg in segs {
                let startDay = Self.sdDayFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(seg.start)))
                seenDays.insert(startDay)
                let endInclusive = max(seg.start, seg.end - 1)
                let endDay = Self.sdDayFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(endInclusive)))
                seenDays.insert(endDay)
            }
            let orderedDays = seenDays.sorted(by: >)
            sdDays = orderedDays
            sdSelectedDay = orderedDays.first ?? ""
            if segs.isEmpty {
                sdError = "SD 卡暂无录像"
            }
        } catch {
            guard sdCameraID == sid else { return }
            sdError = "加载录像失败：\(error.localizedDescription)"
        }
    }

    func sdSegmentsForSelectedDay() -> [SDTimelineSegment] {
        guard let bounds = sdSelectedDayBounds() else { return [] }
        return sdSegments.filter { $0.end > bounds.start && $0.start < bounds.end }
    }

    func sdSelectedDayBounds() -> (start: Int, end: Int)? {
        guard !sdSelectedDay.isEmpty,
              let dayStartDate = Self.sdDayFormatter.date(from: sdSelectedDay) else {
            return nil
        }
        let cal = Calendar.current
        let startOfDay = cal.startOfDay(for: dayStartDate)
        let nextDay = cal.date(byAdding: .day, value: 1, to: startOfDay) ?? startOfDay.addingTimeInterval(86400)
        return (Int(startOfDay.timeIntervalSince1970), Int(nextDay.timeIntervalSince1970))
    }

    func seekSDPlayback(to timestamp: Int, speed: Int? = nil) async {
        guard let cam = cameras.first(where: { $0.id == sdCameraID }), !cam.baseURL.isEmpty else { return }
        let validSpeed: Int
        if let sp = speed, [1, 4, 16].contains(sp) {
            validSpeed = sp
        } else {
            validSpeed = [1, 4, 16].contains(sdSpeed) ? sdSpeed : 1
        }
        sdSeekGen += 1
        let myGen = sdSeekGen
        let hadPrevious = sdPlaying
        sdSpeed = validSpeed
        sdCurrentTS = timestamp
        sdPaused = false
        sdPlaying = true
        sdError = ""
        sdTelemetry = StreamTelemetry(
            connected: false,
            statusText: validSpeed > 1 ? "加载回看 (\(validSpeed)×)" : "加载回看",
            isError: false,
            progress: 12,
            stageText: validSpeed > 1 ? "加载回看 (\(validSpeed)×)…" : "加载回看…",
            phaseStartedAt: CFAbsoluteTimeGetCurrent()
        )
        sdPollTask?.cancel()
        sdPollTask = nil

        // Clean up prior transient SD stream so camera CS2 playback slot is freed cleanly
        let prevName = sdActiveStreamName
        sdActiveStreamName = ""
        if !prevName.isEmpty {
            await go2rtc.deleteStream(name: prevName)
            try? await Task.sleep(nanoseconds: 180_000_000)
        }
        guard sdSeekGen == myGen else { return }

        let srcURL = go2rtc.buildDirectSDSourceURL(base: cam.baseURL, timestamp: timestamp, speed: validSpeed)
        let streamName = "sd_\(cam.id)_\(myGen)"
        let ok = await go2rtc.patchTransientStream(name: streamName, src: srcURL)
        guard sdSeekGen == myGen else {
            await go2rtc.deleteStream(name: streamName)
            return
        }
        guard ok else {
            sdPlayer.stop(keepLastFrame: true)
            sdPlaying = false
            sdError = "无法加载回看"
            return
        }
        sdActiveStreamName = streamName
        sdPlayer.setFitMode(.fit)
        syncAudioPlayers()
        sdPlayer.onTelemetry = { [weak self] t in
            Task { @MainActor [weak self] in
                guard let self, self.sdSeekGen == myGen else { return }
                self.sdTelemetry = t
            }
        }
        sdPlayer.start(url: go2rtc.rtspURL(for: streamName), keepLastFrame: hadPrevious, pacedPlayback: validSpeed >= 4)

        // Poll engine playback position every 700ms to keep timeline cursor synced
        let did = cam.did
        sdPollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 700_000_000)
                guard let self, !Task.isCancelled, self.sdSeekGen == myGen, self.sdPlaying, !self.sdPaused else { break }
                if let st = await self.go2rtc.fetchSDPlaybackStatus(did: did) {
                    guard !Task.isCancelled, self.sdSeekGen == myGen, self.sdPlaying, !self.sdPaused else { break }
                    if st.active, st.isPlayback, st.timestamp > 1_000_000_000 {
                        self.sdCurrentTS = st.timestamp
                    }
                }
            }
        }
    }

    func toggleSDPause() async {
        guard sdPlaying || sdPaused else { return }
        if !sdPaused {
            sdPaused = true
            sdPollTask?.cancel()
            sdPollTask = nil
            sdPlayer.stop(keepLastFrame: true)
            syncAudioPlayers()
            let prev = sdActiveStreamName
            sdActiveStreamName = ""
            if !prev.isEmpty {
                await go2rtc.deleteStream(name: prev)
            }
            sdTelemetry = StreamTelemetry(connected: false, statusText: "已暂停", isError: false)
        } else if sdCurrentTS > 0 {
            await seekSDPlayback(to: sdCurrentTS, speed: sdSpeed)
        }
    }

    func setSDSpeed(_ speed: Int) async {
        guard [1, 4, 16].contains(speed) else { return }
        sdSpeed = speed
        if sdPlaying && !sdPaused && sdCurrentTS > 0 {
            await seekSDPlayback(to: sdCurrentTS, speed: speed)
        }
    }

    func stopSDPlayback() async {
        sdSeekGen += 1
        sdPollTask?.cancel()
        sdPollTask = nil
        sdPlaying = false
        sdPaused = false
        sdPlayer.stop(keepLastFrame: false)
        syncAudioPlayers()
        sdTelemetry = StreamTelemetry(connected: false, statusText: "选择时间点开始回看", isError: false)
        let prev = sdActiveStreamName
        sdActiveStreamName = ""
        if !prev.isEmpty {
            await go2rtc.deleteStream(name: prev)
        }
    }

    // MARK: - Always-Ready Inline Bottom SD Playback (Scrubs Live Tile Directly)

    var inlineFocusCameraID: String {
        if let m = maximizedStream, cameras.contains(where: { $0.id == m }) { return m }
        if !inlineSDCameraID.isEmpty, activeStreams.contains(inlineSDCameraID), cameras.contains(where: { $0.id == inlineSDCameraID }) {
            return inlineSDCameraID
        }
        if let first = activeStreams.first, cameras.contains(where: { $0.id == first }) { return first }
        return cameras.first?.id ?? ""
    }

    private func cleanupInlineSDState(for sid: String) {
        inlineSDSeekGen[sid] = (inlineSDSeekGen[sid] ?? 0) + 1
        inlineSDPollTasks[sid]?.cancel()
        inlineSDPollTasks.removeValue(forKey: sid)
        inlineSDPlaying[sid] = false
        inlineSDCurrentTS.removeValue(forKey: sid)
        if let prev = inlineSDStreamNames.removeValue(forKey: sid), !prev.isEmpty {
            let client = go2rtc
            Task { await client.deleteStream(name: prev) }
        }
    }

    func ensureInlineSDTimeline(for sid: String, forceRefresh: Bool = false) async {
        guard !sid.isEmpty, let cam = cameras.first(where: { $0.id == sid }), !cam.baseURL.isEmpty else { return }
        let switched = (inlineSDCameraID != sid)
        inlineSDCameraID = sid
        inlineSDError = ""

        if !forceRefresh, let cached = sdTimelineCache[sid] {
            inlineSDSegments = cached.segments
            inlineSDDays = cached.days
            if switched || inlineSDSelectedDay.isEmpty || !cached.days.contains(inlineSDSelectedDay) {
                inlineSDSelectedDay = cached.days.first ?? ""
            }
            if cached.segments.isEmpty {
                inlineSDError = "SD 卡暂无录像"
            }
            return
        }

        if switched {
            inlineSDSegments = []
            inlineSDDays = []
            inlineSDSelectedDay = ""
        }
        inlineSDLoading = true
        defer {
            if inlineSDCameraID == sid {
                inlineSDLoading = false
            }
        }
        do {
            let segs = try await go2rtc.fetchSDTimeline(baseURL: cam.baseURL, timeout: 24)
            var seenDays = Set<String>()
            for seg in segs {
                seenDays.insert(Self.sdDayFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(seg.start))))
                let endInc = max(seg.start, seg.end - 1)
                seenDays.insert(Self.sdDayFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(endInc))))
            }
            let orderedDays = seenDays.sorted(by: >)
            sdTimelineCache[sid] = (segments: segs, days: orderedDays)
            guard inlineSDCameraID == sid else { return }
            inlineSDSegments = segs
            inlineSDDays = orderedDays
            if inlineSDSelectedDay.isEmpty || !orderedDays.contains(inlineSDSelectedDay) {
                inlineSDSelectedDay = orderedDays.first ?? ""
            }
            if segs.isEmpty {
                inlineSDError = "SD 卡暂无录像"
            }
        } catch {
            guard inlineSDCameraID == sid else { return }
            inlineSDError = "暂无法加载录像"
        }
    }

    func inlineSDSelectedDayBounds() -> (start: Int, end: Int)? {
        guard !inlineSDSelectedDay.isEmpty,
              let dayStartDate = Self.sdDayFormatter.date(from: inlineSDSelectedDay) else {
            return nil
        }
        let cal = Calendar.current
        let startOfDay = cal.startOfDay(for: dayStartDate)
        let nextDay = cal.date(byAdding: .day, value: 1, to: startOfDay) ?? startOfDay.addingTimeInterval(86400)
        return (Int(startOfDay.timeIntervalSince1970), Int(nextDay.timeIntervalSince1970))
    }

    func inlineSDSegmentsForSelectedDay() -> [SDTimelineSegment] {
        guard let bounds = inlineSDSelectedDayBounds() else { return [] }
        return inlineSDSegments.filter { $0.end > bounds.start && $0.start < bounds.end }
    }

    func seekInlineSD(sid: String, to timestamp: Int, speed: Int? = nil) async {
        guard let cam = cameras.first(where: { $0.id == sid }), !cam.baseURL.isEmpty else { return }
        if !activeStreams.contains(sid) {
            activeStreams.append(sid)
        }
        let validSpeed: Int
        if let sp = speed, [1, 4, 16].contains(sp) {
            validSpeed = sp
        } else {
            let cur = inlineSDSpeed[sid] ?? 1
            validSpeed = [1, 4, 16].contains(cur) ? cur : 1
        }
        let nextGen = (inlineSDSeekGen[sid] ?? 0) + 1
        inlineSDSeekGen[sid] = nextGen
        inlineSDCameraID = sid
        inlineSDSpeed[sid] = validSpeed
        inlineSDCurrentTS[sid] = timestamp
        inlineSDPlaying[sid] = true
        pausedStreams.remove(sid)
        inlineSDPollTasks[sid]?.cancel()
        inlineSDPollTasks.removeValue(forKey: sid)

        telemetryBus.telemetry[sid] = StreamTelemetry(
            connected: false,
            statusText: validSpeed > 1 ? "回看 \(validSpeed)×" : "加载回看",
            isError: false,
            progress: 14,
            stageText: validSpeed > 1 ? "加载回看 (\(validSpeed)×)…" : "加载回看…",
            phaseStartedAt: CFAbsoluteTimeGetCurrent()
        )

        let prevName = inlineSDStreamNames.removeValue(forKey: sid) ?? ""
        if !prevName.isEmpty {
            await go2rtc.deleteStream(name: prevName)
            try? await Task.sleep(nanoseconds: 160_000_000)
        }
        guard inlineSDSeekGen[sid] == nextGen else { return }

        let srcURL = go2rtc.buildDirectSDSourceURL(base: cam.baseURL, timestamp: timestamp, speed: validSpeed)
        let streamName = "sd_inline_\(sid)_\(nextGen)"
        let ok = await go2rtc.patchTransientStream(name: streamName, src: srcURL)
        guard inlineSDSeekGen[sid] == nextGen else {
            await go2rtc.deleteStream(name: streamName)
            return
        }
        guard ok else {
            inlineSDPlaying[sid] = false
            showToast("无法加载回看")
            return
        }
        inlineSDStreamNames[sid] = streamName
        let p = player(for: sid)
        p.setFitMode(fitMode)
        if soundEnabled {
            unmutedStream = sid
        }
        syncAudioPlayers()
        p.start(url: go2rtc.rtspURL(for: streamName), keepLastFrame: true, pacedPlayback: validSpeed >= 4)

        let did = cam.did
        inlineSDPollTasks[sid] = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 800_000_000)
                guard let self, !Task.isCancelled, self.inlineSDSeekGen[sid] == nextGen, self.inlineSDPlaying[sid] == true, !self.pausedStreams.contains(sid) else { break }
                if let st = await self.go2rtc.fetchSDPlaybackStatus(did: did) {
                    guard !Task.isCancelled, self.inlineSDSeekGen[sid] == nextGen, self.inlineSDPlaying[sid] == true else { break }
                    if st.active, st.isPlayback, st.timestamp > 1_000_000_000 {
                        self.inlineSDCurrentTS[sid] = st.timestamp
                    }
                }
            }
        }
    }

    func returnInlineToLive(_ sid: String) async {
        guard let cam = cameras.first(where: { $0.id == sid }) else { return }
        inlineSDSeekGen[sid] = (inlineSDSeekGen[sid] ?? 0) + 1
        inlineSDPollTasks[sid]?.cancel()
        inlineSDPollTasks.removeValue(forKey: sid)
        inlineSDPlaying[sid] = false
        inlineSDCurrentTS.removeValue(forKey: sid)
        inlineSDSpeed[sid] = 1
        let prev = inlineSDStreamNames.removeValue(forKey: sid) ?? ""
        if !prev.isEmpty {
            await go2rtc.deleteStream(name: prev)
        }
        pausedStreams.remove(sid)
        telemetryBus.telemetry[sid] = StreamTelemetry(
            connected: false,
            statusText: "连接中",
            isError: false,
            progress: 16,
            stageText: "切回实时…",
            phaseStartedAt: CFAbsoluteTimeGetCurrent()
        )
        let p = player(for: sid)
        p.setFitMode(fitMode)
        if soundEnabled {
            unmutedStream = sid
        }
        syncAudioPlayers()
        p.start(url: cam.rtspURL, keepLastFrame: true)
        showToast("已返回实时画面")
    }

    func cycleInlineSDSpeed(for sid: String) async {
        let cur = inlineSDSpeed[sid] ?? 1
        let next = (cur == 1) ? 4 : (cur == 4 ? 16 : 1)
        inlineSDSpeed[sid] = next
        if inlineSDPlaying[sid] == true, let ts = inlineSDCurrentTS[sid], ts > 1_000_000_000 {
            await seekInlineSD(sid: sid, to: ts, speed: next)
        } else {
            showToast("回看倍速：\(next)×")
        }
    }

    // MARK: - Local P2P PTZ Joystick Control

    func togglePTZJoystick() {
        if !showPTZJoystick && inlineFocusCameraID.isEmpty {
            showToast("请先选择一台摄像机")
            return
        }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        showPTZJoystick.toggle()
    }

    func sendPTZ(_ sid: String, direction: String) {
        guard !sid.isEmpty, !direction.isEmpty else { return }
        ptzPending[sid] = direction
        drainPTZ(sid)
    }

    private func drainPTZ(_ sid: String) {
        guard !ptzBusy.contains(sid),
              let dir = ptzPending.removeValue(forKey: sid),
              let cam = cameras.first(where: { $0.id == sid }),
              !cam.did.isEmpty else {
            return
        }
        ptzBusy.insert(sid)
        let did = cam.did
        let client = go2rtc
        Task { [weak self] in
            let res = await client.sendPTZ(did: did, direction: dir)
            guard let self else { return }
            self.ptzBusy.remove(sid)
            switch res {
            case .ok:
                break
            case .inactive:
                if dir != "stop" {
                    self.showToast("请先播放画面再控制云台")
                }
            case .failed(let msg):
                if dir != "stop" {
                    self.showToast(msg)
                }
            }
            self.drainPTZ(sid)
        }
    }

    // MARK: - Account Login & Config

    private static let xiaomiQRUserAgent = "APP/com.xiaomi.mihome APPV/6.0.103 iosPassportSDK/3.9.0 iOS/14.4 miHSTS"

    private static func stripXiaomiPrefix(_ text: String) -> String {
        let prefix = "&&&START&&&"
        return text.hasPrefix(prefix) ? String(text.dropFirst(prefix.count)) : text
    }

    func cancelXiaomiOfficialLogin() {
        qrPollTask?.cancel()
        qrPollTask = nil
        qrLoginLoading = false
        showXiaomiWebAuth = false
    }

    func startXiaomiOfficialLogin() {
        qrPollTask?.cancel()
        qrPollTask = nil
        qrLoginLoading = true
        qrErrorText = ""
        qrStatusText = "正在向小米官方申请登录会话…"
        qrImage = nil
        qrLoginURL = nil

        qrPollTask = Task { [weak self] in
            guard let self else { return }
            let cfg = URLSessionConfiguration.ephemeral
            cfg.timeoutIntervalForRequest = 70
            cfg.timeoutIntervalForResource = 260
            let session = URLSession(configuration: cfg)
            defer { session.invalidateAndCancel() }

            let alphabet = Array("abcdefghijklmnopqrstuvwxyz0123456789")
            let deviceID = String((0..<16).map { _ in alphabet.randomElement()! })

            var comps = URLComponents(string: "https://account.xiaomi.com/longPolling/loginUrl")!
            comps.queryItems = [
                URLQueryItem(name: "_group", value: "DEFAULT"),
                URLQueryItem(name: "_qrsize", value: "280"),
                URLQueryItem(name: "qs", value: "?sid=xiaomiio&_json=true"),
                URLQueryItem(name: "bizDeviceType", value: ""),
                URLQueryItem(name: "callback", value: "https://sts.api.io.mi.com/sts"),
                URLQueryItem(name: "_hasLogo", value: "false"),
                URLQueryItem(name: "theme", value: ""),
                URLQueryItem(name: "sid", value: "xiaomiio"),
                URLQueryItem(name: "needTheme", value: "false"),
                URLQueryItem(name: "showActiveX", value: "false"),
                URLQueryItem(name: "serviceParam", value: "{\"checkSafePhone\":false,\"checkSafeAddress\":false,\"lsrp_score\":0.0}"),
                URLQueryItem(name: "_locale", value: "zh_CN"),
                URLQueryItem(name: "_sign", value: ""),
                URLQueryItem(name: "_dc", value: String(Int64(Date().timeIntervalSince1970 * 1000))),
            ]

            guard let url = comps.url else {
                self.qrLoginLoading = false
                self.qrErrorText = "无法构建小米登录地址"
                return
            }

            var req = URLRequest(url: url, timeoutInterval: 15)
            req.setValue(Self.xiaomiQRUserAgent, forHTTPHeaderField: "User-Agent")
            req.setValue("deviceId=\(deviceID); sdkVersion=3.9", forHTTPHeaderField: "Cookie")

            let lpURLString: String
            let qrURLString: String
            let loginURLString: String
            do {
                let (data, resp) = try await session.data(for: req)
                guard (resp as? HTTPURLResponse)?.statusCode == 200 else {
                    self.qrLoginLoading = false
                    self.qrErrorText = "小米登录服务暂不可用"
                    return
                }
                let raw = Self.stripXiaomiPrefix(String(data: data, encoding: .utf8) ?? "")
                guard let jsonData = raw.data(using: .utf8),
                      let obj = try JSONSerialization.jsonObject(with: jsonData) as? [String: Any],
                      (obj["code"] as? Int) == 0 else {
                    self.qrLoginLoading = false
                    self.qrErrorText = "创建小米登录会话失败"
                    return
                }
                qrURLString = obj["qr"] as? String ?? ""
                loginURLString = obj["loginUrl"] as? String ?? ""
                lpURLString = obj["lp"] as? String ?? ""
            } catch {
                if Task.isCancelled { return }
                self.qrLoginLoading = false
                self.qrErrorText = "连接小米官方服务失败：\(error.localizedDescription)"
                return
            }

            guard !lpURLString.isEmpty, let lpURL = URL(string: lpURLString) else {
                self.qrLoginLoading = false
                self.qrErrorText = "小米返回会话缺少轮询地址"
                return
            }

            var fetchedImage: UIImage? = nil
            if let qURL = URL(string: qrURLString), !qrURLString.isEmpty {
                var qReq = URLRequest(url: qURL, timeoutInterval: 10)
                qReq.setValue(Self.xiaomiQRUserAgent, forHTTPHeaderField: "User-Agent")
                if let (imgData, _) = try? await session.data(for: qReq) {
                    fetchedImage = UIImage(data: imgData)
                }
            }
            if Task.isCancelled { return }

            self.qrImage = fetchedImage
            self.qrLoginURL = URL(string: loginURLString)
            self.qrLoginLoading = false
            self.qrStatusText = "等待在小米官方页确认授权或扫码…"

            let deadline = Date().timeIntervalSince1970 + 240
            while !Task.isCancelled && Date().timeIntervalSince1970 < deadline {
                do {
                    var lpReq = URLRequest(url: lpURL, timeoutInterval: 65)
                    lpReq.setValue(Self.xiaomiQRUserAgent, forHTTPHeaderField: "User-Agent")
                    let (data, _) = try await session.data(for: lpReq)
                    let raw = Self.stripXiaomiPrefix(String(data: data, encoding: .utf8) ?? "")
                    guard let jsonData = raw.data(using: .utf8),
                          let obj = try JSONSerialization.jsonObject(with: jsonData) as? [String: Any] else {
                        try? await Task.sleep(nanoseconds: 1_000_000_000)
                        continue
                    }
                    let code = obj["code"] as? Int ?? -1
                    if code == 0 {
                        let uid = "\(obj["userId"] ?? "")"
                        let pt = obj["passToken"] as? String ?? ""
                        if !uid.isEmpty && !pt.isEmpty {
                            self.showXiaomiWebAuth = false
                            await self.saveTokenAccount(uid: uid, passToken: pt)
                            return
                        }
                        self.qrErrorText = "授权成功但未返回完整凭证，请重试"
                        return
                    }
                    if code == 70016 || code == 70022 || code == 87001 {
                        try? await Task.sleep(nanoseconds: 1_000_000_000)
                        continue
                    }
                    let desc = obj["desc"] as? String ?? ""
                    if desc.lowercased().contains("timeout") {
                        continue
                    }
                    self.showXiaomiWebAuth = false
                    self.qrErrorText = desc.isEmpty ? "登录失败 (code=\(code))" : desc
                    return
                } catch {
                    if Task.isCancelled { return }
                    let nsErr = error as NSError
                    if nsErr.domain == NSURLErrorDomain && nsErr.code == NSURLErrorTimedOut {
                        continue
                    }
                    try? await Task.sleep(nanoseconds: 1_500_000_000)
                }
            }
            if !Task.isCancelled {
                self.showXiaomiWebAuth = false
                self.qrStatusText = ""
                self.qrErrorText = "会话已过期，请点击刷新重试"
            }
        }
    }

    func saveTokenAccount(uid: String, passToken: String) async {
        let trimmedUID = uid.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedTok = passToken.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedUID.isEmpty, !trimmedTok.isEmpty else {
            showToast("请填写小米 User ID 和 passToken")
            return
        }
        var cfg = readConfigDict() ?? ["accounts": [:], "region": region]
        var accs = (cfg["accounts"] as? [String: Any]) ?? [:]
        accs[trimmedUID] = ["userId": trimmedUID, "passToken": trimmedTok, "updated_at": Date().timeIntervalSince1970]
        cfg["accounts"] = accs
        cfg["region"] = region
        writeConfigDict(cfg)

        // Hot-reload token via Go API (single writer to go2rtc.yaml once engine is running).
        if !engineReady {
            syncYamlFromConfigIfNeeded()
        }
        if let url = URL(string: "http://127.0.0.1:\(go2rtcPort)/api/xiaomi") {
            var comps = URLComponents()
            comps.queryItems = [
                URLQueryItem(name: "userId", value: trimmedUID),
                URLQueryItem(name: "passToken", value: trimmedTok),
            ]
            var req = URLRequest(url: url, timeoutInterval: 5)
            req.httpMethod = "POST"
            req.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
            req.httpBody = comps.percentEncodedQuery?.data(using: .utf8)
            _ = try? await URLSession.shared.data(for: req)
        }
        selectedAccount = trimmedUID
        showLoginSheet = false
        showToast("已保存，正在加载设备…")
        await loadAccounts()
        await loadCameras()
    }

    func switchAccount(_ uid: String) async {
        guard !uid.isEmpty, uid != selectedAccount else { return }
        for sid in activeStreams { stopStream(sid) }
        activeStreams = []
        pausedStreams = []
        maximizedStream = nil
        selectedAccount = uid
        savePrefs()
        await loadCameras()
        showToast("已切换账号 \(uid)")
    }

    func setRegion(_ newRegion: String) async {
        guard newRegion != region else { return }
        region = newRegion
        savePrefs()
        if !selectedAccount.isEmpty {
            await loadCameras()
        }
    }

    func deleteAccount(_ uid: String) async {
        var cfg = readConfigDict() ?? ["accounts": [:], "region": region]
        var accs = (cfg["accounts"] as? [String: Any]) ?? [:]
        accs.removeValue(forKey: uid)
        cfg["accounts"] = accs
        writeConfigDict(cfg)
        if !engineReady {
            syncYamlFromConfigIfNeeded()
        }

        if var comps = URLComponents(string: "http://127.0.0.1:\(go2rtcPort)/api/xiaomi") {
            comps.queryItems = [URLQueryItem(name: "id", value: uid)]
            if let url = comps.url {
                var req = URLRequest(url: url, timeoutInterval: 5)
                req.httpMethod = "DELETE"
                _ = try? await URLSession.shared.data(for: req)
            }
        }
        if selectedAccount == uid {
            for sid in activeStreams { stopStream(sid) }
            activeStreams = []
            pausedStreams = []
            cameras = []
            selectedAccount = ""
        }
        await loadAccounts()
        if !selectedAccount.isEmpty {
            await loadCameras()
        }
        showToast("已移除账号 \(uid)")
    }

    private func readConfigDict() -> [String: Any]? {
        guard let data = try? Data(contentsOf: configURL),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        return obj
    }

    private func writeConfigDict(_ dict: [String: Any]) {
        if let data = try? JSONSerialization.data(withJSONObject: dict, options: [.prettyPrinted]) {
            try? data.write(to: configURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        }
    }

    private func savedActiveStreams() -> [String] {
        guard let cfg = readConfigDict(),
              let prefs = cfg["ios_prefs"] as? [String: Any],
              let list = prefs["active_streams"] as? [String] else { return [] }
        return list
    }

    private func loadPrefs() {
        guard let cfg = readConfigDict() else { return }
        if let reg = cfg["region"] as? String, !reg.isEmpty { region = reg }
        if let prefs = cfg["ios_prefs"] as? [String: Any] {
            if let lm = prefs["layout"] as? String, let m = IOSLayoutMode(rawValue: lm) { layoutMode = m }
            if let fm = prefs["fit_mode"] as? String, let m = VideoFitMode(rawValue: fm) { fitMode = m }
            if (prefs["ios_thermal_v1"] as? Bool) == true, let sq = prefs["smart_quality"] as? Bool {
                smartQuality = sq
            } else {
                smartQuality = true
            }
        }
    }

    private func savePrefs() {
        var cfg = readConfigDict() ?? ["accounts": [:], "region": region]
        cfg["region"] = region
        cfg["ios_prefs"] = [
            "layout": layoutMode.rawValue,
            "fit_mode": fitMode.rawValue,
            "smart_quality": smartQuality,
            "ios_thermal_v1": true,
            "active_streams": activeStreams,
        ]
        writeConfigDict(cfg)
    }

    // MARK: - Cloud Event Clips (Doorbell / Low-Power Event Recordings)

    func openCloudEvents(for cam: CameraItem) {
        if cloudEventsCamera?.did != cam.did {
            cloudEvents = []
            cloudEventDays = []
            cloudEventsError = ""
        }
        cloudEventsCamera = cam
        showCloudEventsSheet = true
        Task { await fetchCloudEvents(for: cam) }
    }

    func fetchCloudEvents(for cam: CameraItem, days: Int = 7, limit: Int = 100) async {
        guard !selectedAccount.isEmpty, !cam.did.isEmpty else {
            cloudEventsError = "设备信息不完整"
            return
        }
        cloudEventsLoading = true
        cloudEventsError = ""
        defer { cloudEventsLoading = false }

        guard var comps = URLComponents(string: "http://127.0.0.1:\(go2rtcPort)/api/xiaomi/events") else { return }
        comps.queryItems = [
            URLQueryItem(name: "id", value: selectedAccount),
            URLQueryItem(name: "region", value: region),
            URLQueryItem(name: "did", value: cam.did),
            URLQueryItem(name: "model", value: cam.model),
            URLQueryItem(name: "days", value: "\(days)"),
            URLQueryItem(name: "limit", value: "\(limit)"),
        ]
        guard let url = comps.url else { return }

        do {
            var req = URLRequest(url: url, timeoutInterval: 20)
            req.httpMethod = "GET"
            let (data, resp) = try await URLSession.shared.data(for: req)
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            guard code == 200,
                  let root = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                cloudEventsError = "获取录像列表失败，请点左上角刷新重试"
                return
            }
            let rawEvents = root["events"] as? [[String: Any]] ?? []
            // Format event timestamps in iOS system local timezone (embedded Go runtime defaults to UTC on iOS).
            let dayFmt = DateFormatter()
            dayFmt.locale = Locale(identifier: "en_US_POSIX")
            dayFmt.timeZone = .current
            dayFmt.dateFormat = "yyyy-MM-dd"
            let timeFmt = DateFormatter()
            timeFmt.locale = Locale(identifier: "en_US_POSIX")
            timeFmt.timeZone = .current
            timeFmt.dateFormat = "HH:mm:ss"

            var localDays = Set<String>()
            let parsed: [CloudEventItem] = rawEvents.compactMap { e in
                guard let fid = e["file_id"] as? String, !fid.isEmpty else { return nil }
                let ts = (e["create_time"] as? NSNumber)?.int64Value ?? 0
                let day: String
                let timeStr: String
                if ts > 0 {
                    let dt = Date(timeIntervalSince1970: Double(ts) / 1000.0)
                    day = dayFmt.string(from: dt)
                    timeStr = timeFmt.string(from: dt)
                } else {
                    day = e["day"] as? String ?? ""
                    timeStr = e["time_str"] as? String ?? ""
                }
                if !day.isEmpty { localDays.insert(day) }
                let dur = (e["duration"] as? NSNumber)?.doubleValue ?? 0
                let evType = e["event_type"] as? String ?? ""
                let label = e["label"] as? String ?? "门前动态"
                let isAlarm = (e["is_alarm"] as? Bool) ?? true
                let imgPath = e["img_url"] as? String ?? ""
                let clipPath = e["clip_url"] as? String ?? ""
                return CloudEventItem(
                    fileID: fid,
                    createTime: ts,
                    day: day,
                    timeStr: timeStr,
                    duration: dur,
                    eventType: evType,
                    label: label,
                    isAlarm: isAlarm,
                    imgURL: imgPath.isEmpty ? "" : "http://127.0.0.1:\(go2rtcPort)\(imgPath)",
                    clipURL: clipPath.isEmpty ? "" : "http://127.0.0.1:\(go2rtcPort)\(clipPath)"
                )
            }
            cloudEventDays = localDays.sorted(by: >)
            cloudEvents = parsed
            if parsed.isEmpty {
                cloudEventsError = "近 \(days) 天暂无录制视频"
            }
        } catch {
            cloudEventsError = "加载录像失败：\(error.localizedDescription)"
        }
    }

    func fetchCloudEventSegmentURLs(clipURL: String) async throws -> [URL] {
        guard let url = URL(string: clipURL) else {
            throw NSError(domain: "CamDeck", code: -1, userInfo: [NSLocalizedDescriptionKey: "无效录像地址"])
        }
        var req = URLRequest(url: url, timeoutInterval: 18)
        req.httpMethod = "GET"
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard (resp as? HTTPURLResponse)?.statusCode == 200,
              let root = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let segs = root["segments"] as? [[String: Any]] else {
            throw NSError(domain: "CamDeck", code: -2, userInfo: [NSLocalizedDescriptionKey: "获取录像分段失败"])
        }
        let urls: [URL] = segs.compactMap { s in
            guard let path = s["url"] as? String, !path.isEmpty else { return nil }
            if path.hasPrefix("http") { return URL(string: path) }
            return URL(string: "http://127.0.0.1:\(go2rtcPort)\(path)")
        }
        guard !urls.isEmpty else {
            throw NSError(domain: "CamDeck", code: -3, userInfo: [NSLocalizedDescriptionKey: "录像为空"])
        }
        return urls
    }

    func saveCloudVideoFileToPhotos(_ fileURL: URL) async -> Bool {
        let status = await PHPhotoLibrary.requestAuthorization(for: .addOnly)
        guard status == .authorized || status == .limited else {
            showToast("请在系统设置中允许访问相册")
            return false
        }
        do {
            try await PHPhotoLibrary.shared().performChanges {
                PHAssetChangeRequest.creationRequestForAssetFromVideo(atFileURL: fileURL)
            }
            showToast("已保存到相册")
            return true
        } catch {
            showToast("保存失败：\(error.localizedDescription)")
            return false
        }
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
