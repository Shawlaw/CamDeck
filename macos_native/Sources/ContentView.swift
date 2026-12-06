import AVKit
import AppKit
import SwiftUI

// MARK: - Zero-Copy DisplayLayer NSView Bridge

struct DisplayLayerView: NSViewRepresentable {
    let displayLayer: AVSampleBufferDisplayLayer

    func makeNSView(context: Context) -> LayerHostView {
        let v = LayerHostView(displayLayer: displayLayer)
        return v
    }

    func updateNSView(_ nsView: LayerHostView, context: Context) {
        nsView.attach(displayLayer: displayLayer)
    }
}

final class LayerHostView: NSView {
    private var displayLayer: AVSampleBufferDisplayLayer

    init(displayLayer: AVSampleBufferDisplayLayer) {
        self.displayLayer = displayLayer
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        attach(displayLayer: displayLayer)
    }

    required init?(coder: NSCoder) { fatalError() }

    private func syncBackingScale() {
        let scale = window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 2.0
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        layer?.contentsScale = scale
        displayLayer.contentsScale = scale
        CATransaction.commit()
    }

    func attach(displayLayer newLayer: AVSampleBufferDisplayLayer) {
        if self.displayLayer !== newLayer {
            self.displayLayer.removeFromSuperlayer()
            self.displayLayer = newLayer
        }
        if newLayer.superlayer !== self.layer {
            newLayer.removeFromSuperlayer()
            self.layer?.addSublayer(newLayer)
        }
        syncBackingScale()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        newLayer.frame = bounds
        CATransaction.commit()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        syncBackingScale()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        syncBackingScale()
    }

    override func layout() {
        super.layout()
        syncBackingScale()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        displayLayer.frame = bounds
        CATransaction.commit()
    }
}

// MARK: - Isolated Telemetry Leaf Views (Zero Full-Window SwiftUI Re-Diff!)

struct TileStatusPill: View {
    @ObservedObject var telemetryBus: TelemetryBus
    let camID: String
    let camName: String
    let hovered: Bool

    private var stats: StreamTelemetry {
        telemetryBus.telemetry[camID] ?? StreamTelemetry()
    }

    var body: some View {
        HStack(spacing: 6) {
            Circle()
                .fill(stats.connected ? Color(red: 0.22, green: 0.78, blue: 0.45) : (stats.isError ? Color.red : Color.gray))
                .frame(width: 5.5, height: 5.5)
            Text(camName)
                .font(.system(size: 11, weight: .medium))
                .foregroundColor(.white.opacity(0.92))
                .lineLimit(1)
            if hovered || !stats.connected {
                Text(stats.statusText)
                    .font(.system(size: 10, weight: .regular, design: .monospaced))
                    .foregroundColor(.white.opacity(0.6))
                    .lineLimit(1)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(Color.black.opacity(hovered ? 0.58 : 0.42), in: Capsule())
    }
}

struct SidebarRowMeta: View {
    @ObservedObject var telemetryBus: TelemetryBus
    let camID: String
    let model: String
    let playing: Bool

    var body: some View {
        let stats = telemetryBus.telemetry[camID]
        Text(playing && stats?.connected == true ? stats!.statusText : model)
            .font(.system(size: 9.5, design: .monospaced))
            .foregroundColor(.white.opacity(0.38))
            .lineLimit(1)
    }
}

// MARK: - Minimalist Camera Tile (UniFi Protect / Apple Home aesthetic)

struct CameraTileView: View {
    @ObservedObject var store: AppStore
    let cam: CameraItem
    let isPrimary: Bool
    let showPromote: Bool

    @State private var hovered = false

    private var isRec: Bool {
        store.recordingStreams.contains(cam.id)
    }

    var body: some View {
        ZStack {
            // Pure full-bleed hardware video surface
            DisplayLayerView(displayLayer: store.player(for: cam.id).displayLayer)
                .background(Color.black)
                .contentShape(Rectangle())
                .onTapGesture(count: 2) {
                    store.toggleMaximize(cam.id)
                }

            // Whisper-quiet HUD (hidden completely in immersive mode unless hovered)
            if !store.immersiveMode || hovered {
                VStack {
                    // Top-left subtle recording badge only when recording
                    HStack {
                        if isRec {
                            HStack(spacing: 5) {
                                Circle().fill(Color.red).frame(width: 6, height: 6)
                                Text("REC")
                                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                                    .foregroundColor(.white)
                            }
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(.ultraThinMaterial, in: Capsule())
                        }
                        Spacer()
                    }
                    .padding(8)

                    Spacer()

                    // Bottom bar: whisper-quiet label at rest, sleek glass capsule on hover
                    HStack(spacing: 8) {
                        TileStatusPill(telemetryBus: store.telemetryBus, camID: cam.id, camName: cam.name, hovered: hovered)

                        Spacer()

                        if hovered {
                            HStack(spacing: 2) {
                                Menu {
                                    Button("高清 (HD)") { Task { await store.switchQuality(cam.id, to: "hd") } }
                                    Button("标清 (SD)") { Task { await store.switchQuality(cam.id, to: "sd") } }
                                    Button("默认") { Task { await store.switchQuality(cam.id, to: "auto") } }
                                } label: {
                                    Text(cam.subtype == "auto" ? "默认" : cam.subtype.uppercased())
                                        .font(.system(size: 10, weight: .semibold, design: .monospaced))
                                        .foregroundColor(.white.opacity(0.88))
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 3)
                                }
                                .menuStyle(.borderlessButton)
                                .fixedSize()

                                tileIconButton("camera", help: "截图") {
                                    Task { await store.takeSnapshot(cam.id) }
                                }
                                tileIconButton(isRec ? "stop.circle.fill" : "record.circle", tint: isRec ? .red : .white.opacity(0.85), help: isRec ? "停止录像" : "录像") {
                                    store.toggleRecording(cam.id)
                                }
                                if showPromote {
                                    tileIconButton("pin", help: "放主屏") {
                                        store.promoteToPrimary(cam.id)
                                    }
                                }
                                tileIconButton(store.maximizedStream == cam.id ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right", help: "单屏放大") {
                                    store.toggleMaximize(cam.id)
                                }
                                tileIconButton("arrow.clockwise", help: "重连") {
                                    store.reconnect(cam.id)
                                }
                                tileIconButton("xmark", help: "移出画面") {
                                    store.toggleCamera(cam.id)
                                }
                            }
                            .padding(.horizontal, 6)
                            .padding(.vertical, 3)
                            .background(.ultraThinMaterial, in: Capsule())
                            .transition(.opacity.combined(with: .scale(scale: 0.96)))
                        }
                    }
                    .padding(.horizontal, 8)
                    .padding(.bottom, 7)
                }
            }
        }
        .overlay(
            Rectangle()
                .strokeBorder(isRec ? Color.red.opacity(0.65) : Color.white.opacity(hovered ? 0.16 : 0.06), lineWidth: 1)
        )
        .clipped()
        .onHover { inside in
            withAnimation(.easeOut(duration: 0.14)) {
                hovered = inside
            }
        }
    }

    private func tileIconButton(_ symbol: String, tint: Color = .white.opacity(0.85), help: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 11, weight: .medium))
                .foregroundColor(tint)
                .frame(width: 22, height: 20)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(help)
    }
}

// MARK: - Main Minimalist Window

struct ContentView: View {
    @ObservedObject var store: AppStore

    var body: some View {
        ZStack(alignment: .bottom) {
            HStack(spacing: 0) {
                if store.showSidebar && !store.immersiveMode {
                    SidebarView(store: store)
                        .frame(width: 216)
                        .transition(.move(edge: .leading))
                }

                VStack(spacing: 0) {
                    if !store.immersiveMode {
                        TopBarView(store: store)
                    }

                    // Main video canvas or playback preview
                    if let avp = store.playbackPlayer, let clip = store.selectedClip {
                        PlaybackPlayerView(store: store, player: avp, clip: clip)
                    } else {
                        VideoStageView(store: store)
                    }

                    if store.showPlaybackDrawer && !store.immersiveMode {
                        PlaybackDrawerView(store: store)
                            .frame(height: 196)
                            .transition(.move(edge: .bottom))
                    }
                }
            }
            .background(Color.black)

            // Whisper toast notification
            if !store.toastMessage.isEmpty {
                Text(store.toastMessage)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundColor(.white.opacity(0.92))
                    .padding(.horizontal, 14)
                    .padding(.vertical, 7)
                    .background(.ultraThinMaterial, in: Capsule())
                    .overlay(Capsule().strokeBorder(Color.white.opacity(0.12), lineWidth: 0.5))
                    .padding(.bottom, 16)
                    .transition(.opacity.combined(with: .move(edge: .bottom)))
            }

            // Tiny floating exit button in immersive mode
            if store.immersiveMode {
                VStack {
                    HStack {
                        Spacer()
                        Button {
                            withAnimation(.easeOut(duration: 0.16)) { store.immersiveMode = false }
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "eye")
                                Text("退出沉浸 (H)")
                            }
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundColor(.white.opacity(0.75))
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(.ultraThinMaterial, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .padding(10)
                    }
                    Spacer()
                }
            }
        }
        .preferredColorScheme(.dark)
        .sheet(isPresented: $store.showLoginSheet) {
            TokenLoginSheet(store: store)
        }
    }
}

// MARK: - Minimalist Top Bar (36pt, zero Emoji, monochrome SF Symbols)

struct TopBarView: View {
    @ObservedObject var store: AppStore

    var body: some View {
        HStack(spacing: 6) {
            barButton("sidebar.left", active: store.showSidebar, help: "侧栏 (S)") {
                withAnimation(.easeOut(duration: 0.15)) { store.showSidebar.toggle() }
            }

            Divider().frame(height: 14).opacity(0.25)

            // Layout switcher
            HStack(spacing: 2) {
                ForEach(StageLayoutMode.allCases) { mode in
                    barButton(mode.symbol, active: store.layoutMode == mode, help: mode.title) {
                        store.setLayout(mode)
                    }
                }
            }
            .padding(2)
            .background(Color.white.opacity(0.04), in: RoundedRectangle(cornerRadius: 6))

            Spacer()

            // Aspect fill toggle
            Button {
                store.cycleFitMode()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: store.fitMode.symbol)
                        .font(.system(size: 11))
                    Text(store.fitMode.label)
                        .font(.system(size: 11, weight: .medium))
                }
                .foregroundColor(store.fitMode == .fill ? .white : .white.opacity(0.65))
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(Color.white.opacity(store.fitMode == .fill ? 0.11 : 0.04), in: RoundedRectangle(cornerRadius: 6))
            }
            .buttonStyle(.plain)
            .help("切换画面填充：铺满无黑边 / 原比例 16:9 / 拉伸")

            barButton("bolt", active: store.smartQuality, help: "省流模式（主屏高清 / 副屏标清）") {
                store.toggleSmartQuality()
            }

            barButton("clock.arrow.circlepath", active: store.showPlaybackDrawer, help: "录像回看时间轴") {
                store.refreshLocalClips()
                withAnimation(.easeOut(duration: 0.18)) { store.showPlaybackDrawer.toggle() }
            }

            barButton("folder", active: false, help: "打开录像文件夹") {
                store.openFolder(store.recordingsDir)
            }

            barButton("eye.slash", active: store.immersiveMode, help: "沉浸纯画面 (H)") {
                withAnimation(.easeOut(duration: 0.16)) { store.immersiveMode.toggle() }
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 36)
        .background(Color(red: 0.047, green: 0.051, blue: 0.063))
        .overlay(alignment: .bottom) {
            Rectangle().fill(Color.white.opacity(0.06)).frame(height: 0.5)
        }
    }

    private func barButton(_ symbol: String, active: Bool, help: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 12, weight: .medium))
                .foregroundColor(active ? .white : Color(white: 0.55))
                .frame(width: 26, height: 24)
                .background(active ? Color.white.opacity(0.12) : Color.clear, in: RoundedRectangle(cornerRadius: 5))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(help)
    }
}

// MARK: - Minimalist Sidebar (216pt, zero visual noise)

struct SidebarView: View {
    @ObservedObject var store: AppStore

    var body: some View {
        VStack(spacing: 0) {
            // Minimal header
            HStack {
                Text("摄像机")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundColor(.white.opacity(0.85))
                Text("\(store.cameras.count)")
                    .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                    .foregroundColor(.white.opacity(0.45))
                Spacer()
                Button {
                    Task { await store.loadCameras() }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11))
                        .foregroundColor(.white.opacity(0.55))
                }
                .buttonStyle(.plain)
                .help("刷新设备列表")

                Button {
                    store.showLoginSheet = true
                } label: {
                    Image(systemName: "person.badge.plus")
                        .font(.system(size: 11.5))
                        .foregroundColor(.white.opacity(0.55))
                }
                .buttonStyle(.plain)
                .help("添加 / 切换账号")
            }
            .padding(.horizontal, 12)
            .frame(height: 36)
            .overlay(alignment: .bottom) {
                Rectangle().fill(Color.white.opacity(0.06)).frame(height: 0.5)
            }

            // Camera list
            ScrollView {
                LazyVStack(spacing: 3) {
                    ForEach(store.cameras) { cam in
                        let playing = store.activeStreams.contains(cam.id)
                        Button {
                            store.toggleCamera(cam.id)
                        } label: {
                            HStack(spacing: 8) {
                                Circle()
                                    .fill(playing ? Color(red: 0.22, green: 0.78, blue: 0.45) : Color.white.opacity(0.22))
                                    .frame(width: 6, height: 6)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(cam.name)
                                        .font(.system(size: 12, weight: playing ? .medium : .regular))
                                        .foregroundColor(playing ? .white : .white.opacity(0.68))
                                        .lineLimit(1)
                                    SidebarRowMeta(telemetryBus: store.telemetryBus, camID: cam.id, model: cam.model, playing: playing)
                                }
                                Spacer()
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                            .background(playing ? Color.white.opacity(0.08) : Color.clear, in: RoundedRectangle(cornerRadius: 6))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(8)
            }

            // Whisper-quiet footer
            HStack(spacing: 6) {
                Circle()
                    .fill(store.engineReady ? Color(red: 0.22, green: 0.78, blue: 0.45) : Color.orange)
                    .frame(width: 5.5, height: 5.5)
                Text(store.engineReady ? "Media Engine" : "启动中...")
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundColor(.white.opacity(0.45))
                Spacer()
                if !store.selectedAccount.isEmpty {
                    Text(store.selectedAccount)
                        .font(.system(size: 9.5, design: .monospaced))
                        .foregroundColor(.white.opacity(0.32))
                }
                Text("v\(Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.4.4")")
                    .font(.system(size: 9.5, design: .monospaced))
                    .foregroundColor(.white.opacity(0.38))
            }
            .padding(.horizontal, 12)
            .frame(height: 28)
            .overlay(alignment: .top) {
                Rectangle().fill(Color.white.opacity(0.06)).frame(height: 0.5)
            }
        }
        .background(Color(red: 0.047, green: 0.051, blue: 0.063))
        .overlay(alignment: .trailing) {
            Rectangle().fill(Color.white.opacity(0.06)).frame(width: 0.5)
        }
    }
}

// MARK: - Zero-Waste Video Stage (1pt hairline grid, 100% area utilization)

struct VideoStageView: View {
    @ObservedObject var store: AppStore

    private var activeCams: [CameraItem] {
        store.activeStreams.compactMap { sid in store.cameras.first(where: { $0.id == sid }) }
    }

    var body: some View {
        GeometryReader { geo in
            if activeCams.isEmpty {
                VStack(spacing: 12) {
                    Image(systemName: "video.slash")
                        .font(.system(size: 28, weight: .ultraLight))
                        .foregroundColor(.white.opacity(0.3))
                    Text(store.cameras.isEmpty ? "请先登录小米账号" : "在左侧点击摄像头开始监控")
                        .font(.system(size: 13))
                        .foregroundColor(.white.opacity(0.5))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(Color.black)
            } else if let maxID = store.maximizedStream, let cam = activeCams.first(where: { $0.id == maxID }) {
                CameraTileView(store: store, cam: cam, isPrimary: true, showPromote: false)
                    .frame(width: geo.size.width, height: geo.size.height)
            } else {
                stageContent(size: geo.size)
            }
        }
        .background(Color.black)
    }

    @ViewBuilder
    private func stageContent(size: CGSize) -> some View {
        switch store.layoutMode {
        case .single:
            if let cam = activeCams.first {
                CameraTileView(store: store, cam: cam, isPrimary: true, showPromote: false)
                    .frame(width: size.width, height: size.height)
            }

        case .heroLR:
            if activeCams.count == 1 {
                CameraTileView(store: store, cam: activeCams[0], isPrimary: true, showPromote: false)
                    .frame(width: size.width, height: size.height)
            } else {
                let primaryW = size.width * store.heroSplitRatio
                let subW = max(120, size.width - primaryW - 1)
                let subs = Array(activeCams.dropFirst())
                HStack(spacing: 1) {
                    CameraTileView(store: store, cam: activeCams[0], isPrimary: true, showPromote: false)
                        .frame(width: primaryW, height: size.height)
                    VStack(spacing: 1) {
                        ForEach(subs) { cam in
                            CameraTileView(store: store, cam: cam, isPrimary: false, showPromote: true)
                                .frame(width: subW, height: max(80, (size.height - CGFloat(subs.count - 1)) / CGFloat(subs.count)))
                        }
                    }
                }
            }

        case .heroTB:
            if activeCams.count == 1 {
                CameraTileView(store: store, cam: activeCams[0], isPrimary: true, showPromote: false)
                    .frame(width: size.width, height: size.height)
            } else {
                let primaryH = size.height * store.heroSplitRatio
                let subH = max(90, size.height - primaryH - 1)
                let subs = Array(activeCams.dropFirst())
                VStack(spacing: 1) {
                    CameraTileView(store: store, cam: activeCams[0], isPrimary: true, showPromote: false)
                        .frame(width: size.width, height: primaryH)
                    HStack(spacing: 1) {
                        ForEach(subs) { cam in
                            CameraTileView(store: store, cam: cam, isPrimary: false, showPromote: true)
                                .frame(width: max(100, (size.width - CGFloat(subs.count - 1)) / CGFloat(subs.count)), height: subH)
                        }
                    }
                }
            }

        case .grid4, .grid9:
            let limit = store.layoutMode == .grid4 ? 4 : 9
            let shown = Array(activeCams.prefix(limit))
            let cols = shown.count <= 1 ? 1 : (shown.count <= 4 ? 2 : 3)
            let rows = Int(ceil(Double(shown.count) / Double(cols)))
            let cellW = max(80, (size.width - CGFloat(cols - 1)) / CGFloat(cols))
            let cellH = max(60, (size.height - CGFloat(rows - 1)) / CGFloat(rows))

            VStack(spacing: 1) {
                ForEach(0..<rows, id: \.self) { r in
                    HStack(spacing: 1) {
                        ForEach(0..<cols, id: \.self) { c in
                            let idx = r * cols + c
                            if idx < shown.count {
                                CameraTileView(store: store, cam: shown[idx], isPrimary: false, showPromote: false)
                                    .frame(width: cellW, height: cellH)
                            } else {
                                Color.black.frame(width: cellW, height: cellH)
                            }
                        }
                    }
                }
            }
        }
    }
}

// MARK: - Playback Drawer & Native AVPlayer (回看功能)

struct PlaybackPlayerView: View {
    @ObservedObject var store: AppStore
    let player: AVPlayer
    let clip: RecordingClip

    var body: some View {
        ZStack(alignment: .top) {
            VideoPlayer(player: player)
                .background(Color.black)

            HStack(spacing: 10) {
                Button {
                    store.closeClipPlayer()
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: "chevron.left")
                        Text("返回实时监控")
                    }
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundColor(.white)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .background(.ultraThinMaterial, in: Capsule())
                }
                .buttonStyle(.plain)

                Text(clip.name)
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundColor(.white.opacity(0.85))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .background(.ultraThinMaterial, in: Capsule())

                Spacer()

                HStack(spacing: 4) {
                    ForEach([Float(1.0), Float(2.0), Float(4.0)], id: \.self) { rate in
                        Button("\(Int(rate))x") {
                            store.setPlaybackRate(rate)
                        }
                        .buttonStyle(.plain)
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundColor(store.playbackRate == rate ? .black : .white.opacity(0.8))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(store.playbackRate == rate ? Color.white : Color.white.opacity(0.12), in: Capsule())
                    }
                }
                .padding(3)
                .background(.ultraThinMaterial, in: Capsule())
            }
            .padding(10)
        }
    }
}

struct PlaybackDrawerView: View {
    @ObservedObject var store: AppStore

    private var displayedClips: [RecordingClip] {
        store.playbackSource == "cloud" ? store.cloudClips : store.clips
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "clock.arrow.circlepath")
                    .font(.system(size: 11.5))
                    .foregroundColor(.white.opacity(0.7))
                Text("回看时间轴")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundColor(.white.opacity(0.9))

                // Source segmented pill: Local vs Xiaomi Cloud
                HStack(spacing: 2) {
                    sourceTab("本地录像", id: "local")
                    sourceTab("云端 24h", id: "cloud")
                }
                .padding(2)
                .background(Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 6))

                if store.playbackSource == "cloud", !store.cameras.isEmpty {
                    Menu {
                        ForEach(store.cameras) { cam in
                            Button(cam.name) {
                                Task { await store.fetchCloudEvents(for: cam.id) }
                            }
                        }
                    } label: {
                        let curName = store.cameras.first(where: { $0.id == store.playbackCameraID })?.name ?? store.cameras.first?.name ?? "选择摄像机"
                        HStack(spacing: 4) {
                            Text(curName)
                            Image(systemName: "chevron.down").font(.system(size: 8.5))
                        }
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundColor(.white.opacity(0.8))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color.white.opacity(0.07), in: RoundedRectangle(cornerRadius: 5))
                    }
                    .menuStyle(.borderlessButton)
                    .fixedSize()
                }

                Text("\(displayedClips.count) 条")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundColor(.white.opacity(0.4))

                Spacer()

                Button {
                    if store.playbackSource == "cloud" {
                        Task { await store.fetchCloudEvents() }
                    } else {
                        store.refreshLocalClips()
                    }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11))
                        .foregroundColor(.white.opacity(0.55))
                }
                .buttonStyle(.plain)

                if store.playbackSource == "local" {
                    Button {
                        store.openFolder(store.recordingsDir)
                    } label: {
                        Text("打开目录")
                            .font(.system(size: 11))
                            .foregroundColor(.white.opacity(0.65))
                    }
                    .buttonStyle(.plain)
                }

                Button {
                    store.closeClipPlayer()
                    withAnimation(.easeOut(duration: 0.16)) { store.showPlaybackDrawer = false }
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11))
                        .foregroundColor(.white.opacity(0.55))
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 12)
            .frame(height: 34)
            .overlay(alignment: .bottom) {
                Rectangle().fill(Color.white.opacity(0.06)).frame(height: 0.5)
            }

            // 24-Hour Visual Timeline Strip (UniFi Protect style)
            Timeline24hBar(clips: displayedClips, selectedID: store.selectedClip?.id) { clip in
                store.playClip(clip)
            }
            .frame(height: 44)
            .padding(.horizontal, 12)
            .overlay(alignment: .bottom) {
                Rectangle().fill(Color.white.opacity(0.05)).frame(height: 0.5)
            }

            if store.playbackSource == "cloud" && store.loadingCloudClips {
                HStack(spacing: 8) {
                    ProgressView().scaleEffect(0.65)
                    Text("正在加载云端录像…")
                        .font(.system(size: 11.5))
                        .foregroundColor(.white.opacity(0.55))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if displayedClips.isEmpty {
                VStack(spacing: 5) {
                    Text(store.playbackSource == "cloud" ? "近 24 小时暂无云端录像" : "暂无本地录像")
                        .font(.system(size: 12))
                        .foregroundColor(.white.opacity(0.45))
                    Text(store.playbackSource == "cloud" ? "可切换顶部摄像机查看其他设备" : "悬停画面点击录像按钮即可保存视频")
                        .font(.system(size: 10.5))
                        .foregroundColor(.white.opacity(0.3))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    LazyHStack(spacing: 8) {
                        ForEach(displayedClips) { clip in
                            let selected = store.selectedClip?.id == clip.id
                            Button {
                                store.playClip(clip)
                            } label: {
                                VStack(alignment: .leading, spacing: 5) {
                                    HStack {
                                        Image(systemName: clip.isCloud ? "cloud.fill" : "play.circle.fill")
                                            .font(.system(size: 13))
                                            .foregroundColor(selected ? .white : (clip.isCloud ? Color(red: 0.25, green: 0.72, blue: 1.0) : .white.opacity(0.55)))
                                        Spacer()
                                        Text(clip.isCloud ? "\(clip.sizeBytes)s" : ByteCountFormatter.string(fromByteCount: clip.sizeBytes, countStyle: .file))
                                            .font(.system(size: 9.5, design: .monospaced))
                                            .foregroundColor(.white.opacity(0.45))
                                    }
                                    Text(clip.name)
                                        .font(.system(size: 11, weight: .medium))
                                        .foregroundColor(.white.opacity(0.9))
                                        .lineLimit(2)
                                    Text(clip.date.formatted(date: .abbreviated, time: .shortened))
                                        .font(.system(size: 9.5, design: .monospaced))
                                        .foregroundColor(.white.opacity(0.4))
                                }
                                .padding(9)
                                .frame(width: 175, height: 86, alignment: .topLeading)
                                .background(selected ? Color.white.opacity(0.14) : Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 8))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 8)
                                        .strokeBorder(selected ? Color.white.opacity(0.35) : Color.white.opacity(0.07), lineWidth: 1)
                                )
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                }
            }
        }
        .background(Color(red: 0.043, green: 0.047, blue: 0.059))
        .overlay(alignment: .top) {
            Rectangle().fill(Color.white.opacity(0.08)).frame(height: 0.5)
        }
    }

    private func sourceTab(_ title: String, id: String) -> some View {
        let active = store.playbackSource == id
        return Button {
            store.playbackSource = id
            if id == "cloud" {
                Task { await store.fetchCloudEvents() }
            } else {
                store.refreshLocalClips()
            }
        } label: {
            Text(title)
                .font(.system(size: 10.5, weight: active ? .semibold : .regular))
                .foregroundColor(active ? .white : .white.opacity(0.5))
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(active ? Color.white.opacity(0.12) : Color.clear, in: RoundedRectangle(cornerRadius: 4.5))
        }
        .buttonStyle(.plain)
    }
}

struct Timeline24hBar: View {
    let clips: [RecordingClip]
    let selectedID: String?
    let onSelect: (RecordingClip) -> Void

    private let now = Date()

    var body: some View {
        GeometryReader { geo in
            let w = max(1, geo.size.width)
            let start = now.addingTimeInterval(-24 * 3600)
            ZStack(alignment: .bottomLeading) {
                // Base track
                RoundedRectangle(cornerRadius: 3)
                    .fill(Color.white.opacity(0.05))
                    .frame(height: 14)
                    .padding(.bottom, 16)

                // Hour ticks every 3h
                ForEach(0..<9, id: \.self) { idx in
                    let frac = CGFloat(idx) / 8.0
                    let tickDate = start.addingTimeInterval(Double(idx) * 3.0 * 3600.0)
                    let x = frac * w
                    VStack(spacing: 2) {
                        Rectangle().fill(Color.white.opacity(0.16)).frame(width: 1, height: 6)
                        Text(idx == 8 ? "现在" : hourLabel(tickDate))
                            .font(.system(size: 8.5, design: .monospaced))
                            .foregroundColor(.white.opacity(0.35))
                    }
                    .position(x: min(max(14, x), w - 14), y: 34)
                }

                // Event / recording markers on 24h bar
                ForEach(clips) { clip in
                    let dt = clip.date.timeIntervalSince(start)
                    if dt >= 0 && dt <= 24 * 3600 {
                        let x = CGFloat(dt / (24 * 3600)) * w
                        let isSel = clip.id == selectedID
                        Button {
                            onSelect(clip)
                        } label: {
                            RoundedRectangle(cornerRadius: 2)
                                .fill(isSel ? Color.white : (clip.isCloud ? Color(red: 0.25, green: 0.72, blue: 1.0) : Color(red: 0.22, green: 0.78, blue: 0.45)))
                                .frame(width: isSel ? 6 : 4, height: isSel ? 18 : 14)
                        }
                        .buttonStyle(.plain)
                        .position(x: min(max(3, x), w - 3), y: 15)
                        .help("\(clip.name) · \(clip.date.formatted(date: .omitted, time: .shortened))")
                    }
                }
            }
        }
    }

    private func hourLabel(_ d: Date) -> String {
        let f = DateFormatter()
        f.dateFormat = "HH:mm"
        return f.string(from: d)
    }
}

// MARK: - Minimalist Account Sheet

struct TokenLoginSheet: View {
    @ObservedObject var store: AppStore
    @State private var uid = ""
    @State private var token = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("添加小米账号")
                    .font(.system(size: 15, weight: .semibold))
                Spacer()
                Button("取消") { store.showLoginSheet = false }
                    .buttonStyle(.plain)
                    .foregroundColor(.secondary)
            }
            Text("如需切换账号，可填写 User ID 和 passToken")
                .font(.system(size: 11.5))
                .foregroundColor(.secondary)
            TextField("小米 User ID", text: $uid)
                .textFieldStyle(.roundedBorder)
            SecureField("passToken (V1:...)", text: $token)
                .textFieldStyle(.roundedBorder)
            HStack {
                Spacer()
                Button("保存并加载") {
                    Task { await store.saveTokenAccount(uid: uid, passToken: token) }
                }
                .buttonStyle(.borderedProminent)
            }
        }
        .padding(20)
        .frame(width: 380)
    }
}
