import AVKit
import SwiftUI
import UIKit

// MARK: - Zero-Copy iOS AVSampleBufferDisplayLayer UIView Bridge

struct IOSDisplayLayerView: UIViewRepresentable {
    let displayLayer: AVSampleBufferDisplayLayer

    func makeUIView(context: Context) -> IOSLayerHostView {
        IOSLayerHostView(displayLayer: displayLayer)
    }

    func updateUIView(_ uiView: IOSLayerHostView, context: Context) {
        uiView.attach(displayLayer: displayLayer)
    }
}

final class IOSLayerHostView: UIView {
    private var displayLayer: AVSampleBufferDisplayLayer

    init(displayLayer: AVSampleBufferDisplayLayer) {
        self.displayLayer = displayLayer
        super.init(frame: .zero)
        backgroundColor = .black
        clipsToBounds = true
        attach(displayLayer: displayLayer)
    }

    required init?(coder: NSCoder) { fatalError() }

    func attach(displayLayer newLayer: AVSampleBufferDisplayLayer) {
        if self.displayLayer !== newLayer {
            self.displayLayer.removeFromSuperlayer()
            self.displayLayer = newLayer
        }
        if newLayer.superlayer !== self.layer {
            newLayer.removeFromSuperlayer()
            self.layer.addSublayer(newLayer)
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        newLayer.frame = bounds
        CATransaction.commit()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        displayLayer.frame = bounds
        CATransaction.commit()
    }
}

// MARK: - Smooth Percentage Loading Overlay (Isolated Leaf View — Zero Parent Diff)

private func smoothLoadingPercent(base: Int, phaseStartedAt: Double, isError: Bool, now: Double) -> Int {
    if isError { return 0 }
    let clamped = max(0, min(100, base))
    if clamped >= 100 || clamped == 0 { return clamped }
    let ceiling: Int
    switch clamped {
    case ..<18: ceiling = 17
    case 18..<34: ceiling = 32
    case 34..<58: ceiling = 56
    case 58..<76: ceiling = 74
    case 76..<86: ceiling = 84
    case 86..<92: ceiling = 91
    default: ceiling = 98
    }
    guard ceiling > clamped, phaseStartedAt > 0 else { return clamped }
    let elapsed = max(0.0, now - phaseStartedAt)
    let gain = Double(ceiling - clamped) * (1.0 - exp(-elapsed / 2.2))
    return min(ceiling, clamped + Int(floor(gain)))
}

struct IOSLoadingProgressCard: View {
    let percent: Int
    let title: String
    let stageText: String
    var isError: Bool = false
    var isCompact: Bool = false

    private var accentColor: Color {
        isError ? Color(red: 0.97, green: 0.44, blue: 0.44) : Color(red: 0.22, green: 0.85, blue: 0.56)
    }

    var body: some View {
        VStack(spacing: isCompact ? 5 : 8) {
            Text("\(max(0, min(100, percent)))%")
                .font(.system(size: isCompact ? 20 : 28, weight: .bold, design: .monospaced))
                .foregroundColor(isError ? accentColor : .white)
                .monospacedDigit()

            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule()
                        .fill(Color.white.opacity(0.14))
                    Capsule()
                        .fill(accentColor)
                        .frame(width: max(4, geo.size.width * CGFloat(max(0, min(100, percent))) / 100.0))
                }
            }
            .frame(width: isCompact ? 88 : 148, height: isCompact ? 3.5 : 4.5)

            if !title.isEmpty {
                Text(title)
                    .font(.system(size: isCompact ? 10.5 : 12.5, weight: .semibold))
                    .foregroundColor(.white.opacity(0.92))
                    .lineLimit(1)
            }
            if !stageText.isEmpty {
                Text(stageText)
                    .font(.system(size: isCompact ? 9.5 : 11))
                    .foregroundColor(isError ? accentColor.opacity(0.92) : .white.opacity(0.55))
                    .lineLimit(1)
            }
        }
        .padding(.horizontal, isCompact ? 10 : 18)
        .padding(.vertical, isCompact ? 8 : 14)
    }
}

struct IOSTileLoadingOverlay: View {
    @ObservedObject var telemetryBus: TelemetryBus
    let camID: String
    let camName: String
    let isCompact: Bool

    private var stats: StreamTelemetry {
        telemetryBus.telemetry[camID] ?? StreamTelemetry(
            connected: false,
            statusText: "连接中",
            isError: false,
            progress: 12,
            stageText: "正在连接摄像机…",
            phaseStartedAt: CFAbsoluteTimeGetCurrent()
        )
    }

    var body: some View {
        if !stats.connected {
            TimelineView(.periodic(from: .now, by: 0.15)) { _ in
                let pct = smoothLoadingPercent(
                    base: stats.progress,
                    phaseStartedAt: stats.phaseStartedAt,
                    isError: stats.isError,
                    now: CFAbsoluteTimeGetCurrent()
                )
                let stage = stats.stageText.isEmpty ? stats.statusText : stats.stageText
                ZStack {
                    Color.black.opacity(0.76)
                    IOSLoadingProgressCard(
                        percent: pct,
                        title: camName,
                        stageText: stage,
                        isError: stats.isError,
                        isCompact: isCompact
                    )
                }
            }
            .allowsHitTesting(false)
        }
    }
}

struct IOSDirectLoadingOverlay: View {
    let telemetry: StreamTelemetry
    let title: String
    var isCompact: Bool = false

    var body: some View {
        if !telemetry.connected {
            TimelineView(.periodic(from: .now, by: 0.15)) { _ in
                let pct = smoothLoadingPercent(
                    base: telemetry.progress,
                    phaseStartedAt: telemetry.phaseStartedAt,
                    isError: telemetry.isError,
                    now: CFAbsoluteTimeGetCurrent()
                )
                let stage = telemetry.stageText.isEmpty ? telemetry.statusText : telemetry.stageText
                ZStack {
                    Color.black.opacity(0.74)
                    IOSLoadingProgressCard(
                        percent: pct,
                        title: title,
                        stageText: stage,
                        isError: telemetry.isError,
                        isCompact: isCompact
                    )
                }
            }
            .allowsHitTesting(false)
        }
    }
}

// MARK: - Isolated Telemetry Leaf Pill (Zero Parent SwiftUI Diff)

struct IOSTileStatusPill: View {
    @ObservedObject var telemetryBus: TelemetryBus
    let camID: String
    let camName: String
    let showDetails: Bool

    private var stats: StreamTelemetry {
        telemetryBus.telemetry[camID] ?? StreamTelemetry()
    }

    var body: some View {
        HStack(spacing: 5) {
            Circle()
                .fill(stats.connected ? Color(red: 0.22, green: 0.80, blue: 0.46) : (stats.isError ? Color.red : Color.gray))
                .frame(width: 5.5, height: 5.5)
            Text(camName)
                .font(.system(size: 11, weight: .medium))
                .foregroundColor(.white.opacity(0.92))
                .lineLimit(1)
            if showDetails || !stats.connected {
                let label = (!stats.connected && !stats.isError && stats.progress > 0 && stats.progress < 100)
                    ? "\(stats.statusText) \(stats.progress)%"
                    : stats.statusText
                Text(label)
                    .font(.system(size: 9.5, design: .monospaced))
                    .foregroundColor(.white.opacity(0.62))
                    .lineLimit(1)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(Color.black.opacity(0.48), in: Capsule())
    }
}

// MARK: - Camera Tile (Touch-First Minimalist OLED)

struct IOSCameraTileView: View {
    @ObservedObject var store: IOSAppStore
    let cam: CameraItem
    let isMaximized: Bool
    var isPrimary: Bool = false
    var isSubTile: Bool = false

    @State private var zoomScale: CGFloat = 1.0
    @State private var lastZoomScale: CGFloat = 1.0
    @State private var panOffset: CGSize = .zero
    @State private var lastPanOffset: CGSize = .zero

    private var isRec: Bool { store.recordingStreams.contains(cam.id) }
    private var isPaused: Bool { store.isPaused(cam.id) }

    private func clampedOffset(_ proposed: CGSize, scale: CGFloat, in size: CGSize) -> CGSize {
        guard scale > 1.01 else { return .zero }
        let maxX = max(0, (size.width * (scale - 1.0)) / 2.0)
        let maxY = max(0, (size.height * (scale - 1.0)) / 2.0)
        return CGSize(
            width: min(max(proposed.width, -maxX), maxX),
            height: min(max(proposed.height, -maxY), maxY)
        )
    }

    var body: some View {
        ZStack {
            if isPaused {
                Color(red: 0.06, green: 0.065, blue: 0.075)
                VStack(spacing: isSubTile ? 6 : 10) {
                    Image(systemName: "play.fill")
                        .font(.system(size: isSubTile ? 14 : 18, weight: .semibold))
                        .foregroundColor(.white)
                        .frame(width: isSubTile ? 36 : 48, height: isSubTile ? 36 : 48)
                        .background(Color.white.opacity(0.12), in: Circle())
                        .overlay(Circle().strokeBorder(Color.white.opacity(0.22), lineWidth: 1))
                    Text(cam.name)
                        .font(.system(size: isSubTile ? 10.5 : 12.5, weight: .semibold))
                        .foregroundColor(.white.opacity(0.92))
                        .lineLimit(1)
                    Text("点击播放")
                        .font(.system(size: isSubTile ? 9.5 : 10.5))
                        .foregroundColor(.white.opacity(0.45))
                }
                .padding(isSubTile ? 6 : 12)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .contentShape(Rectangle())
                .onTapGesture {
                    store.playStream(cam.id)
                }

                if isPrimary && !isMaximized && store.layoutMode == .hero {
                    VStack {
                        HStack {
                            Text("主屏")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundColor(.white)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2.5)
                                .background(Color.white.opacity(0.20), in: Capsule())
                            Spacer()
                        }
                        .padding(8)
                        Spacer()
                    }
                    .allowsHitTesting(false)
                }
            } else {
                GeometryReader { tileGeo in
                    IOSDisplayLayerView(displayLayer: store.player(for: cam.id).displayLayer)
                        .scaleEffect(isMaximized ? zoomScale : 1.0)
                        .offset(isMaximized ? panOffset : .zero)
                        .background(Color.black)
                        .contentShape(Rectangle())
                        .gesture(
                            MagnificationGesture()
                                .onChanged { val in
                                    guard isMaximized else { return }
                                    let nextScale = min(max(1.0, lastZoomScale * val), 4.0)
                                    zoomScale = nextScale
                                    panOffset = clampedOffset(panOffset, scale: nextScale, in: tileGeo.size)
                                }
                                .onEnded { _ in
                                    lastZoomScale = zoomScale
                                    lastPanOffset = panOffset
                                    if zoomScale <= 1.02 {
                                        zoomScale = 1.0
                                        lastZoomScale = 1.0
                                        panOffset = .zero
                                        lastPanOffset = .zero
                                    }
                                }
                        )
                        .simultaneousGesture(
                            DragGesture(minimumDistance: 6)
                                .onChanged { val in
                                    guard isMaximized, zoomScale > 1.02 else { return }
                                    let next = CGSize(
                                        width: lastPanOffset.width + val.translation.width,
                                        height: lastPanOffset.height + val.translation.height
                                    )
                                    panOffset = clampedOffset(next, scale: zoomScale, in: tileGeo.size)
                                }
                                .onEnded { _ in
                                    guard isMaximized, zoomScale > 1.02 else { return }
                                    lastPanOffset = panOffset
                                }
                        )
                        .onTapGesture(count: 2) {
                            if isMaximized && zoomScale > 1.02 {
                                withAnimation(.easeOut(duration: 0.16)) {
                                    zoomScale = 1.0
                                    lastZoomScale = 1.0
                                    panOffset = .zero
                                    lastPanOffset = .zero
                                }
                                return
                            }
                            zoomScale = 1.0
                            lastZoomScale = 1.0
                            panOffset = .zero
                            lastPanOffset = .zero
                            withAnimation(.easeOut(duration: 0.18)) {
                                store.toggleMaximize(cam.id)
                            }
                        }
                        .onTapGesture(count: 1) {
                            withAnimation(.easeOut(duration: 0.16)) {
                                store.showHUD.toggle()
                            }
                        }
                }
            }

            if !isPaused {
                IOSTileLoadingOverlay(
                    telemetryBus: store.telemetryBus,
                    camID: cam.id,
                    camName: cam.name,
                    isCompact: isSubTile
                )
            }

            if !isPaused && (store.showHUD || isRec) {
                VStack {
                    HStack {
                        if isPrimary && !isMaximized && store.layoutMode == .hero {
                            Text("主屏")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundColor(.white)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2.5)
                                .background(Color.white.opacity(0.20), in: Capsule())
                        }
                        if isRec {
                            HStack(spacing: 4) {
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
                        if store.showHUD && isMaximized {
                            HStack(spacing: 6) {
                                Menu {
                                    Button("高清 (HD)") { Task { await store.switchQuality(cam.id, to: "hd") } }
                                    Button("标清 (SD)") { Task { await store.switchQuality(cam.id, to: "sd") } }
                                } label: {
                                    Text(cam.subtype.uppercased())
                                        .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                                        .foregroundColor(.white)
                                        .padding(.horizontal, 8)
                                        .padding(.vertical, 5)
                                        .background(.ultraThinMaterial, in: Capsule())
                                }
                                tileBtn("pause.fill") { store.pauseStream(cam.id) }
                                tileBtn("camera") { Task { await store.takeSnapshot(cam.id) } }
                                tileBtn(isRec ? "stop.circle.fill" : "record.circle", tint: isRec ? .red : .white) {
                                    store.toggleRecording(cam.id)
                                }
                                tileBtn("arrow.clockwise") { store.reconnect(cam.id) }
                                tileBtn("arrow.down.right.and.arrow.up.left") {
                                    withAnimation(.easeOut(duration: 0.18)) {
                                        zoomScale = 1.0
                                        lastZoomScale = 1.0
                                        panOffset = .zero
                                        lastPanOffset = .zero
                                        store.toggleMaximize(cam.id)
                                    }
                                }
                            }
                        }
                    }
                    .padding(8)

                    Spacer()

                    if store.showHUD {
                        HStack {
                            IOSTileStatusPill(
                                telemetryBus: store.telemetryBus,
                                camID: cam.id,
                                camName: cam.name,
                                showDetails: isMaximized
                            )
                            Spacer(minLength: 4)
                            if !isMaximized && !isSubTile {
                                HStack(spacing: 4) {
                                    tileBtn("pause.fill", tint: .white.opacity(0.85)) {
                                        store.pauseStream(cam.id)
                                    }
                                    tileBtn("camera") { Task { await store.takeSnapshot(cam.id) } }
                                    tileBtn(isRec ? "stop.circle.fill" : "record.circle", tint: isRec ? .red : .white.opacity(0.85)) {
                                        store.toggleRecording(cam.id)
                                    }
                                }
                            }
                        }
                        .padding(.horizontal, 8)
                        .padding(.bottom, 7)
                    }
                }
            }
        }
        .overlay(
            Rectangle()
                .strokeBorder(
                    isRec ? Color.red.opacity(0.65) : (isPrimary && store.layoutMode == .hero ? Color.white.opacity(0.28) : Color.white.opacity(0.08)),
                    lineWidth: isPrimary && store.layoutMode == .hero ? 1.0 : 0.5
                )
        )
        .clipped()
        .contextMenu {
            if !isPrimary {
                Button {
                    withAnimation(.easeOut(duration: 0.2)) { store.promotePrimary(cam.id) }
                } label: {
                    Label("设为主屏", systemImage: "star.fill")
                }
            }
            Button {
                store.toggleStreamPause(cam.id)
            } label: {
                Label(isPaused ? "播放画面" : "待机省电", systemImage: isPaused ? "play.fill" : "pause.fill")
            }
            Button { Task { await store.switchQuality(cam.id, to: "hd") } } label: {
                Label("切换高清 (HD)", systemImage: "sparkles.tv")
            }
            Button { Task { await store.switchQuality(cam.id, to: "sd") } } label: {
                Label("切换流畅 (SD)", systemImage: "tv")
            }
            Button { store.reconnect(cam.id) } label: {
                Label("重新连接", systemImage: "arrow.clockwise")
            }
            Divider()
            Button(role: .destructive) {
                store.removeCamera(cam.id)
            } label: {
                Label("移出画面", systemImage: "xmark.circle")
            }
        }
    }

    private func tileBtn(_ symbol: String, tint: Color = .white, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 12, weight: .medium))
                .foregroundColor(tint)
                .frame(width: 28, height: 28)
                .background(.ultraThinMaterial, in: Circle())
        }
        .buttonStyle(.plain)
    }
}

// MARK: - Main Adaptive iOS Screen

struct IOSContentView: View {
    @ObservedObject var store: IOSAppStore

    private var activeCams: [CameraItem] {
        store.activeStreams.compactMap { sid in store.cameras.first(where: { $0.id == sid }) }
    }

    var body: some View {
        GeometryReader { geo in
            let isLandscape = geo.size.width > geo.size.height
            let floatingHUD = isLandscape || store.maximizedStream != nil || store.layoutMode == .single

            ZStack(alignment: .bottom) {
                Color.black.ignoresSafeArea()

                if floatingHUD {
                    // Overlay HUD over full-bleed stage so toggling HUD never resizes or jumps video
                    ZStack {
                        stageContainer(isLandscape: isLandscape)

                        VStack(spacing: 0) {
                            if store.showHUD {
                                topToolbar(isLandscape: isLandscape)
                                    .transition(.opacity)
                            }
                            Spacer()
                            if store.showHUD && !isLandscape && !store.cameras.isEmpty {
                                bottomCameraStrip
                                    .transition(.opacity)
                            }
                        }
                    }
                } else {
                    VStack(spacing: 0) {
                        if store.showHUD {
                            topToolbar(isLandscape: isLandscape)
                        }

                        stageContainer(isLandscape: isLandscape)

                        if store.showHUD && !store.cameras.isEmpty {
                            bottomCameraStrip
                        }
                    }
                }

                if !store.toastMessage.isEmpty {
                    Text(store.toastMessage)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundColor(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(.ultraThinMaterial, in: Capsule())
                        .padding(.bottom, isLandscape ? 16 : 64)
                        .transition(.opacity.combined(with: .move(edge: .bottom)))
                }
            }
        }
        .preferredColorScheme(.dark)
        .statusBarHidden(!store.showHUD)
        .sheet(isPresented: $store.showLoginSheet) {
            IOSLoginSheet(store: store)
        }
        .sheet(isPresented: $store.showPlaybackSheet) {
            IOSPlaybackSheet(store: store)
        }
    }

    private func stageContainer(isLandscape: Bool) -> some View {
        GeometryReader { stageGeo in
            if activeCams.isEmpty {
                emptyState
            } else if let maxID = store.maximizedStream,
                      let cam = activeCams.first(where: { $0.id == maxID }) {
                IOSCameraTileView(store: store, cam: cam, isMaximized: true)
                    .frame(width: stageGeo.size.width, height: stageGeo.size.height)
            } else {
                gridStage(size: stageGeo.size, isLandscape: isLandscape)
            }
        }
    }

    private func topToolbar(isLandscape: Bool) -> some View {
        HStack(spacing: 5) {
            HStack(spacing: 5) {
                Circle()
                    .fill(store.engineReady ? Color(red: 0.22, green: 0.80, blue: 0.46) : Color.orange)
                    .frame(width: 6, height: 6)
                Text("CamDeck")
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundColor(.white)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
            }

            Spacer(minLength: 4)

            if !store.activeStreams.isEmpty {
                Button {
                    store.toggleAllPlayback()
                } label: {
                    Image(systemName: store.anyPlaying ? "pause.fill" : "play.fill")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundColor(store.anyPlaying ? .white.opacity(0.9) : Color(red: 0.22, green: 0.80, blue: 0.46))
                        .frame(width: 26, height: 26)
                        .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 7))
                }
                .buttonStyle(.plain)
            }

            HStack(spacing: 2) {
                ForEach(IOSLayoutMode.allCases) { mode in
                    Button {
                        withAnimation(.easeOut(duration: 0.16)) { store.setLayout(mode) }
                    } label: {
                        Image(systemName: mode.symbol)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundColor(store.layoutMode == mode ? .white : .white.opacity(0.45))
                            .frame(width: 25, height: 24)
                            .background(store.layoutMode == mode ? Color.white.opacity(0.14) : Color.clear, in: RoundedRectangle(cornerRadius: 6))
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(2)
            .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))

            Button {
                store.cycleFitMode()
            } label: {
                Image(systemName: store.fitMode.symbol)
                    .font(.system(size: 12))
                    .foregroundColor(.white.opacity(0.85))
                    .frame(width: 26, height: 26)
                    .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 7))
            }
            .buttonStyle(.plain)

            Button {
                store.refreshLocalClips()
                store.showPlaybackSheet = true
            } label: {
                Image(systemName: "clock.arrow.circlepath")
                    .font(.system(size: 12))
                    .foregroundColor(.white.opacity(0.85))
                    .frame(width: 26, height: 26)
                    .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 7))
            }
            .buttonStyle(.plain)

            Button {
                store.showLoginSheet = true
            } label: {
                Image(systemName: "person.crop.circle")
                    .font(.system(size: 13))
                    .foregroundColor(.white.opacity(0.85))
                    .frame(width: 26, height: 26)
                    .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 7))
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, isLandscape ? 6 : 8)
        .background(Color(red: 0.04, green: 0.045, blue: 0.055))
    }

    @ViewBuilder
    private func gridStage(size: CGSize, isLandscape: Bool) -> some View {
        switch store.layoutMode {
        case .single:
            if let cam = activeCams.first {
                IOSCameraTileView(store: store, cam: cam, isMaximized: true)
                    .frame(width: size.width, height: size.height)
            }
        case .stack2:
            let shown = Array(activeCams.prefix(2))
            if isLandscape {
                HStack(spacing: 1) {
                    ForEach(shown) { cam in
                        IOSCameraTileView(store: store, cam: cam, isMaximized: false)
                            .frame(width: (size.width - CGFloat(shown.count - 1)) / CGFloat(shown.count), height: size.height)
                    }
                }
            } else {
                VStack(spacing: 1) {
                    ForEach(shown) { cam in
                        IOSCameraTileView(store: store, cam: cam, isMaximized: false)
                            .frame(width: size.width, height: (size.height - CGFloat(shown.count - 1)) / CGFloat(shown.count))
                    }
                }
            }
        case .hero:
            if activeCams.count <= 1, let first = activeCams.first {
                IOSCameraTileView(store: store, cam: first, isMaximized: true, isPrimary: true)
                    .frame(width: size.width, height: size.height)
            } else {
                let subs = Array(activeCams.dropFirst().prefix(3))
                if isLandscape {
                    let pw = size.width * 0.72
                    let sw = size.width - pw - 1
                    HStack(spacing: 1) {
                        IOSCameraTileView(store: store, cam: activeCams[0], isMaximized: false, isPrimary: true)
                            .frame(width: pw, height: size.height)
                        VStack(spacing: 1) {
                            ForEach(subs) { cam in
                                IOSCameraTileView(store: store, cam: cam, isMaximized: false, isPrimary: false, isSubTile: true)
                                    .frame(width: sw, height: (size.height - CGFloat(subs.count - 1)) / CGFloat(subs.count))
                            }
                        }
                    }
                } else {
                    let ph = size.height * 0.62
                    let sh = size.height - ph - 1
                    VStack(spacing: 1) {
                        IOSCameraTileView(store: store, cam: activeCams[0], isMaximized: false, isPrimary: true)
                            .frame(width: size.width, height: ph)
                        HStack(spacing: 1) {
                            ForEach(subs) { cam in
                                IOSCameraTileView(store: store, cam: cam, isMaximized: false, isPrimary: false, isSubTile: true)
                                    .frame(width: (size.width - CGFloat(subs.count - 1)) / CGFloat(subs.count), height: sh)
                            }
                        }
                    }
                }
            }
        case .grid4:
            let shown = Array(activeCams.prefix(4))
            let cols = shown.count <= 1 ? 1 : (isLandscape ? 2 : (shown.count <= 2 ? 1 : 2))
            let rows = Int(ceil(Double(shown.count) / Double(cols)))
            let cw = max(80, (size.width - CGFloat(cols - 1)) / CGFloat(cols))
            let ch = max(80, (size.height - CGFloat(rows - 1)) / CGFloat(rows))
            VStack(spacing: 1) {
                ForEach(0..<rows, id: \.self) { r in
                    HStack(spacing: 1) {
                        ForEach(0..<cols, id: \.self) { c in
                            let idx = r * cols + c
                            if idx < shown.count {
                                IOSCameraTileView(store: store, cam: shown[idx], isMaximized: false, isPrimary: idx == 0)
                                    .frame(width: cw, height: ch)
                            } else {
                                Color.black.frame(width: cw, height: ch)
                            }
                        }
                    }
                }
            }
        }
    }

    private var bottomCameraStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(store.cameras) { cam in
                    let on = store.activeStreams.contains(cam.id)
                    let isMain = store.activeStreams.first == cam.id
                    let paused = store.isPaused(cam.id)
                    Button {
                        store.toggleCamera(cam.id)
                    } label: {
                        HStack(spacing: 5) {
                            Circle()
                                .fill(on ? (paused ? Color.orange : Color(red: 0.22, green: 0.80, blue: 0.46)) : Color.white.opacity(0.25))
                                .frame(width: 6, height: 6)
                            if isMain && on {
                                Text("主")
                                    .font(.system(size: 9.5, weight: .bold))
                                    .foregroundColor(.black)
                                    .padding(.horizontal, 4)
                                    .padding(.vertical, 1)
                                    .background(Color.white.opacity(0.9), in: RoundedRectangle(cornerRadius: 3))
                            }
                            Text(cam.name)
                                .font(.system(size: 11.5, weight: on ? .semibold : .regular))
                                .foregroundColor(on ? .white : .white.opacity(0.55))
                                .lineLimit(1)
                        }
                        .padding(.horizontal, 11)
                        .padding(.vertical, 7)
                        .background(on ? Color.white.opacity(0.14) : Color.white.opacity(0.05), in: Capsule())
                        .overlay(
                            Capsule().strokeBorder(isMain && on ? Color.white.opacity(0.45) : Color.clear, lineWidth: 0.8)
                        )
                    }
                    .buttonStyle(.plain)
                    .contextMenu {
                        if !isMain {
                            Button {
                                withAnimation(.easeOut(duration: 0.2)) { store.promotePrimary(cam.id) }
                            } label: {
                                Label("设为主屏", systemImage: "star.fill")
                            }
                        }
                        if on {
                            Button {
                                store.toggleStreamPause(cam.id)
                            } label: {
                                Label(paused ? "播放画面" : "待机省电", systemImage: paused ? "play.fill" : "pause.fill")
                            }
                            Button(role: .destructive) {
                                store.removeCamera(cam.id)
                            } label: {
                                Label("移出画面", systemImage: "xmark.circle")
                            }
                        } else {
                            Button {
                                store.promotePrimary(cam.id)
                            } label: {
                                Label("加入并设为主屏", systemImage: "plus.circle")
                            }
                        }
                    }
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
        }
        .background(Color(red: 0.04, green: 0.045, blue: 0.055))
    }

    private var emptyState: some View {
        Group {
            if store.bootLoading {
                TimelineView(.periodic(from: .now, by: 0.15)) { _ in
                    let pct = smoothLoadingPercent(
                        base: store.bootProgress,
                        phaseStartedAt: store.bootPhaseStartedAt,
                        isError: false,
                        now: CFAbsoluteTimeGetCurrent()
                    )
                    IOSLoadingProgressCard(
                        percent: pct,
                        title: "CamDeck",
                        stageText: store.bootStageText,
                        isError: false,
                        isCompact: false
                    )
                }
            } else {
                VStack(spacing: 14) {
                    Image(systemName: "video.slash")
                        .font(.system(size: 32, weight: .ultraLight))
                        .foregroundColor(.white.opacity(0.35))
                    Text(store.cameras.isEmpty ? "尚未加载小米摄像头" : "在下方选择要观看的摄像头")
                        .font(.system(size: 14))
                        .foregroundColor(.white.opacity(0.6))
                    if store.cameras.isEmpty {
                        Button("配置小米账号") { store.showLoginSheet = true }
                            .buttonStyle(.borderedProminent)
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

// MARK: - Login & Playback Sheets

struct IOSLoginSheet: View {
    @ObservedObject var store: IOSAppStore
    @State private var uid = ""
    @State private var token = ""
    @FocusState private var focusedField: Field?

    private enum Field { case uid, token }

    private let regions: [(code: String, label: String)] = [
        ("cn", "中国大陆 (CN)"),
        ("sg", "新加坡 (SG)"),
        ("de", "欧洲 (DE)"),
        ("us", "美国 (US)"),
        ("i2", "印度 (IN)"),
        ("ru", "俄罗斯 (RU)"),
    ]

    var body: some View {
        NavigationStack {
            Form {
                Section("添加小米账号（内置独立引擎，支持 4G/5G/Wi-Fi）") {
                    TextField("小米 User ID", text: $uid)
                        .keyboardType(.numberPad)
                        .focused($focusedField, equals: .uid)
                    SecureField("passToken (V1:...)", text: $token)
                        .autocorrectionDisabled()
                        .textInputAutocapitalization(.never)
                        .focused($focusedField, equals: .token)
                }
                Section {
                    Button("保存并加载摄像机") {
                        focusedField = nil
                        Task { await store.saveTokenAccount(uid: uid, passToken: token) }
                    }
                    .frame(maxWidth: .infinity)
                }
                Section("服务器地区") {
                    Picker("小米云地区", selection: Binding(
                        get: { store.region },
                        set: { newReg in Task { await store.setRegion(newReg) } }
                    )) {
                        ForEach(regions, id: \.code) { r in
                            Text(r.label).tag(r.code)
                        }
                    }
                }
                if !store.accounts.isEmpty {
                    Section("已保存账号（点击切换，左滑移除）") {
                        ForEach(store.accounts, id: \.self) { acc in
                            Button {
                                Task {
                                    await store.switchAccount(acc)
                                    store.showLoginSheet = false
                                }
                            } label: {
                                HStack {
                                    Text(acc).foregroundColor(.primary)
                                    Spacer()
                                    if acc == store.selectedAccount {
                                        Image(systemName: "checkmark")
                                            .foregroundColor(Color(red: 0.22, green: 0.80, blue: 0.46))
                                    }
                                }
                            }
                            .swipeActions(edge: .trailing) {
                                Button(role: .destructive) {
                                    Task { await store.deleteAccount(acc) }
                                } label: {
                                    Label("移除", systemImage: "trash")
                                }
                            }
                        }
                        if !store.selectedAccount.isEmpty {
                            Button("重新拉取设备列表") {
                                Task {
                                    await store.loadCameras()
                                    store.showLoginSheet = false
                                }
                            }
                        }
                    }
                }
            }
            .navigationTitle("账号设置")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { store.showLoginSheet = false }
                }
                ToolbarItemGroup(placement: .keyboard) {
                    Spacer()
                    Button("完成") { focusedField = nil }
                }
            }
        }
        .preferredColorScheme(.dark)
    }
}

struct IOSPlaybackSheet: View {
    @ObservedObject var store: IOSAppStore
    @State private var tab: Int = 0 // 0 = SD卡回看, 1 = 本地录像
    @State private var scrubTS: Int? = nil
    @State private var viewCenterTS: Double = 0
    @State private var zoomIndex: Int = 3 // Default 1小时; 0=2分钟, 1=5分钟, 2=15分钟, 3=1小时, 4=4小时, 5=24小时
    @State private var dragStartCenter: Double? = nil
    @State private var pinchBaseSpan: Double? = nil
    @State private var showJumpPicker: Bool = false
    @State private var jumpHour: Int = 0
    @State private var jumpMinute: Int = 0
    @State private var jumpSecond: Int = 0

    private static let zoomPresets: [(span: Double, label: String, major: Int, minor: Int, showSeconds: Bool)] = [
        (120,   "2分钟",  30,    5,    true),
        (300,   "5分钟",  60,    10,   false),
        (900,   "15分钟", 180,   30,   false),
        (3600,  "1小时",  900,   180,  false),
        (14400, "4小时",  3600,  600,  false),
        (86400, "24小时", 21600, 3600, false),
    ]

    private static let timeFmt: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss"
        return f
    }()

    private static let hmFmt: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm"
        return f
    }()

    private func formatTS(_ ts: Int) -> String {
        guard ts > 1_000_000_000 else { return "--:--:--" }
        return Self.timeFmt.string(from: Date(timeIntervalSince1970: TimeInterval(ts)))
    }

    private func formatTick(_ ts: Int, showSeconds: Bool) -> String {
        let date = Date(timeIntervalSince1970: TimeInterval(ts))
        return showSeconds ? Self.timeFmt.string(from: date) : Self.hmFmt.string(from: date)
    }

    private func currentZoom() -> (span: Double, label: String, major: Int, minor: Int, showSeconds: Bool) {
        let idx = max(0, min(Self.zoomPresets.count - 1, zoomIndex))
        return Self.zoomPresets[idx]
    }

    private func clampedCenter(_ center: Double, bounds: (start: Int, end: Int)) -> Double {
        return max(Double(bounds.start), min(Double(bounds.end), center))
    }

    private func ensureInitialCenter(bounds: (start: Int, end: Int), segs: [SDTimelineSegment]) {
        if viewCenterTS >= Double(bounds.start) && viewCenterTS <= Double(bounds.end) {
            return
        }
        if store.sdCurrentTS >= bounds.start && store.sdCurrentTS <= bounds.end {
            viewCenterTS = Double(store.sdCurrentTS)
        } else if let latest = segs.last {
            viewCenterTS = Double(latest.end)
        } else {
            viewCenterTS = Double(bounds.start + 43200)
        }
    }

    private func openJumpPicker(activeTS: Int, bounds: (start: Int, end: Int)) {
        let base = (activeTS >= bounds.start && activeTS < bounds.end) ? activeTS : Int(clampedCenter(viewCenterTS, bounds: bounds))
        let comps = Calendar.current.dateComponents([.hour, .minute, .second], from: Date(timeIntervalSince1970: TimeInterval(base)))
        jumpHour = max(0, min(23, comps.hour ?? 0))
        jumpMinute = max(0, min(59, comps.minute ?? 0))
        jumpSecond = max(0, min(59, comps.second ?? 0))
        showJumpPicker = true
    }

    private func stepPlayback(by delta: Int, bounds: (start: Int, end: Int)?, segs: [SDTimelineSegment]) {
        guard !segs.isEmpty else { return }
        let base: Int
        if let s = scrubTS {
            base = s
        } else if store.sdCurrentTS > 1_000_000_000 {
            base = store.sdCurrentTS
        } else {
            base = segs.last?.start ?? 0
        }
        var next = base + delta
        if let b = bounds {
            next = max(b.start, min(b.end - 1, next))
        }
        let target = snapToNearestSegment(next, in: segs)
        viewCenterTS = Double(target)
        Task { await store.seekSDPlayback(to: target) }
    }

    private func snapToNearestSegment(_ target: Int, in segs: [SDTimelineSegment]) -> Int {
        guard !segs.isEmpty else { return target }
        if segs.contains(where: { target >= $0.start && target < $0.end }) {
            return target
        }
        if let nearest = segs.min(by: { min(abs($0.start - target), abs($0.end - target)) < min(abs($1.start - target), abs($1.end - target)) }) {
            return target >= nearest.end ? max(nearest.start, nearest.end - 2) : nearest.start
        }
        return target
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                Picker("回看来源", selection: $tab) {
                    Text("SD 卡回看").tag(0)
                    Text("本地录像 (\(store.clips.count))").tag(1)
                }
                .pickerStyle(.segmented)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)

                if tab == 0 {
                    sdPlaybackBody
                } else {
                    localClipsBody
                }
            }
            .navigationTitle("录像回看")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("完成") {
                        store.closeClipPlayer()
                        Task { await store.stopSDPlayback() }
                        store.showPlaybackSheet = false
                    }
                }
            }
        }
        .preferredColorScheme(.dark)
        .task {
            await store.openSDPlaybackIfNeeded()
        }
        .onChange(of: tab) { _, newTab in
            if newTab == 1 {
                Task { await store.stopSDPlayback() }
                store.refreshLocalClips()
            } else {
                store.closeClipPlayer()
                Task { await store.openSDPlaybackIfNeeded() }
            }
        }
        .onDisappear {
            store.closeClipPlayer()
            Task { await store.stopSDPlayback() }
        }
    }

    private var sdPlaybackBody: some View {
        let daySegs = store.sdSegmentsForSelectedDay()
        let dayBounds = store.sdSelectedDayBounds()
        let activeTS = scrubTS ?? store.sdCurrentTS

        return VStack(spacing: 0) {
            // Camera selector & refresh bar
            HStack(spacing: 10) {
                Picker("摄像机", selection: Binding(
                    get: { store.sdCameraID },
                    set: { sid in Task { await store.loadSDTimeline(for: sid) } }
                )) {
                    ForEach(store.cameras) { cam in
                        Text(cam.name).tag(cam.id)
                    }
                }
                .pickerStyle(.menu)
                .tint(.white)

                Spacer()

                if store.sdLoadingTimeline {
                    ProgressView().scaleEffect(0.8)
                }
                Button {
                    Task { await store.loadSDTimeline(for: store.sdCameraID) }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundColor(.white.opacity(0.85))
                }
                .disabled(store.sdLoadingTimeline || store.sdCameraID.isEmpty)
            }
            .padding(.horizontal, 14)
            .padding(.bottom, 8)

            // VideoToolbox hardware playback viewport
            ZStack {
                IOSDisplayLayerView(displayLayer: store.sdPlayer.displayLayer)
                    .background(Color.black)

                if store.sdPlaying && !store.sdTelemetry.connected {
                    IOSDirectLoadingOverlay(
                        telemetry: store.sdTelemetry,
                        title: store.sdSpeed > 1 ? "SD 卡回看 (\(store.sdSpeed)×)" : "SD 卡回看",
                        isCompact: false
                    )
                } else if !store.sdPlaying && !store.sdPaused {
                    if store.sdLoadingTimeline {
                        TimelineView(.periodic(from: .now, by: 0.15)) { _ in
                            let elapsed = max(0.0, CFAbsoluteTimeGetCurrent() - store.sdTimelineStartedAt)
                            let pct = min(94, 18 + Int(floor(76.0 * (1.0 - exp(-elapsed / 2.8)))))
                            IOSLoadingProgressCard(
                                percent: pct,
                                title: "SD 卡时间轴",
                                stageText: "正在读取录像索引…",
                                isError: false,
                                isCompact: false
                            )
                        }
                    } else {
                        VStack(spacing: 8) {
                            Image(systemName: "sdcard")
                                .font(.system(size: 26, weight: .light))
                                .foregroundColor(.white.opacity(0.45))
                            Text(store.sdError.isEmpty ? "在下方时间轴点选录像开始回看" : store.sdError)
                                .font(.caption)
                                .foregroundColor(.white.opacity(0.65))
                                .multilineTextAlignment(.center)
                                .padding(.horizontal, 20)
                        }
                    }
                }

                VStack {
                    HStack {
                        if activeTS > 1_000_000_000 {
                            Button {
                                if let b = dayBounds {
                                    openJumpPicker(activeTS: activeTS, bounds: b)
                                }
                            } label: {
                                HStack(spacing: 4) {
                                    Text(formatTS(activeTS))
                                        .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                                    Image(systemName: "clock.badge.checkmark")
                                        .font(.system(size: 10))
                                        .foregroundColor(Color(red: 0.22, green: 0.85, blue: 0.56))
                                }
                                .foregroundColor(.white)
                                .padding(.horizontal, 9)
                                .padding(.vertical, 4)
                                .background(.ultraThinMaterial, in: Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                        Spacer()
                        if store.sdPlaying || store.sdPaused {
                            Text(store.sdTelemetry.statusText)
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundColor(store.sdTelemetry.isError ? .red : .white.opacity(0.9))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 4)
                                .background(.ultraThinMaterial, in: Capsule())
                        }
                    }
                    .padding(8)
                    Spacer()
                }
            }
            .frame(height: 225)
            .clipped()

            // Transport & speed controls (-30s / -5s / Play / +5s / +30s + 1x/4x/16x)
            HStack(spacing: 10) {
                Button {
                    stepPlayback(by: -30, bounds: dayBounds, segs: daySegs)
                } label: {
                    Image(systemName: "gobackward.30")
                        .font(.system(size: 14, weight: .medium))
                }
                .disabled(daySegs.isEmpty)

                Button {
                    stepPlayback(by: -5, bounds: dayBounds, segs: daySegs)
                } label: {
                    Image(systemName: "gobackward.5")
                        .font(.system(size: 15, weight: .semibold))
                }
                .disabled(daySegs.isEmpty)

                Button {
                    if store.sdPlaying || store.sdPaused {
                        Task { await store.toggleSDPause() }
                    } else if let latest = daySegs.last {
                        viewCenterTS = Double(latest.start)
                        Task { await store.seekSDPlayback(to: latest.start) }
                    }
                } label: {
                    Image(systemName: (store.sdPlaying && !store.sdPaused) ? "pause.fill" : "play.fill")
                        .font(.system(size: 15, weight: .bold))
                        .frame(width: 34, height: 34)
                        .background(Color.white.opacity(0.14), in: Circle())
                }
                .disabled(daySegs.isEmpty)

                Button {
                    stepPlayback(by: 5, bounds: dayBounds, segs: daySegs)
                } label: {
                    Image(systemName: "goforward.5")
                        .font(.system(size: 15, weight: .semibold))
                }
                .disabled(daySegs.isEmpty)

                Button {
                    stepPlayback(by: 30, bounds: dayBounds, segs: daySegs)
                } label: {
                    Image(systemName: "goforward.30")
                        .font(.system(size: 14, weight: .medium))
                }
                .disabled(daySegs.isEmpty)

                Spacer()

                HStack(spacing: 4) {
                    ForEach([1, 4, 16], id: \.self) { spd in
                        Button("\(spd)×") {
                            Task { await store.setSDSpeed(spd) }
                        }
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundColor(store.sdSpeed == spd ? .black : .white)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                        .background(
                            store.sdSpeed == spd ? Color(red: 0.22, green: 0.80, blue: 0.46) : Color.white.opacity(0.12),
                            in: Capsule()
                        )
                    }
                }
            }
            .foregroundColor(.white)
            .padding(.horizontal, 14)
            .padding(.vertical, 9)
            .background(Color(red: 0.06, green: 0.065, blue: 0.08))

            // Day pills
            if !store.sdDays.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(store.sdDays, id: \.self) { day in
                            let selected = (day == store.sdSelectedDay)
                            Button(day) {
                                store.sdSelectedDay = day
                            }
                            .font(.system(size: 11.5, weight: selected ? .semibold : .regular, design: .monospaced))
                            .foregroundColor(selected ? .black : .white.opacity(0.8))
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(selected ? Color.white : Color.white.opacity(0.09), in: Capsule())
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 7)
                }
            }

            // Zoomable precision center-needle timeline ruler (2分钟 ~ 24小时 + pinch + HH:mm:ss jump)
            if let bounds = dayBounds {
                let zp = currentZoom()
                let centerVal = (viewCenterTS >= Double(bounds.start) && viewCenterTS <= Double(bounds.end))
                    ? viewCenterTS
                    : Double(activeTS >= bounds.start && activeTS <= bounds.end ? activeTS : (daySegs.last?.end ?? (bounds.start + 43200)))
                let halfSpan = zp.span / 2.0
                let viewStart = centerVal - halfSpan
                let viewEnd = centerVal + halfSpan
                let displayTS = scrubTS ?? (activeTS >= bounds.start && activeTS <= bounds.end ? activeTS : Int(centerVal))

                VStack(spacing: 6) {
                    // Precision header: tappable HH:mm:ss pill + zoom - / label / +
                    HStack(spacing: 8) {
                        Button {
                            openJumpPicker(activeTS: displayTS, bounds: bounds)
                        } label: {
                            HStack(spacing: 5) {
                                Circle()
                                    .fill(scrubTS != nil ? Color.orange : Color(red: 0.22, green: 0.85, blue: 0.56))
                                    .frame(width: 6, height: 6)
                                Text(formatTS(displayTS))
                                    .font(.system(size: 13, weight: .bold, design: .monospaced))
                                    .foregroundColor(.white)
                                Text("精调")
                                    .font(.system(size: 10, weight: .medium))
                                    .foregroundColor(Color(red: 0.45, green: 0.90, blue: 0.70))
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 4)
                            .background(Color.white.opacity(0.08), in: Capsule())
                        }
                        .buttonStyle(.plain)

                        Spacer()

                        HStack(spacing: 6) {
                            Button {
                                if zoomIndex < Self.zoomPresets.count - 1 {
                                    zoomIndex += 1
                                }
                            } label: {
                                Image(systemName: "minus.magnifyingglass")
                                    .font(.system(size: 12.5, weight: .semibold))
                                    .frame(width: 26, height: 24)
                                    .background(Color.white.opacity(0.09), in: RoundedRectangle(cornerRadius: 6))
                            }
                            .disabled(zoomIndex >= Self.zoomPresets.count - 1)

                            Text(zp.label)
                                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                .foregroundColor(.white.opacity(0.85))
                                .frame(minWidth: 42)

                            Button {
                                if zoomIndex > 0 {
                                    zoomIndex -= 1
                                }
                            } label: {
                                Image(systemName: "plus.magnifyingglass")
                                    .font(.system(size: 12.5, weight: .semibold))
                                    .frame(width: 26, height: 24)
                                    .background(Color.white.opacity(0.09), in: RoundedRectangle(cornerRadius: 6))
                            }
                            .disabled(zoomIndex <= 0)
                        }
                        .foregroundColor(.white)
                    }

                    // Sliding ruler under fixed center playhead needle
                    GeometryReader { geo in
                        let w = max(1.0, geo.size.width)
                        ZStack {
                            RoundedRectangle(cornerRadius: 8)
                                .fill(Color.white.opacity(0.06))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 8)
                                        .stroke(Color.white.opacity(0.10), lineWidth: 1)
                                )

                            Canvas { ctx, size in
                                let rulerH: CGFloat = 18
                                let barH = max(14, size.height - rulerH - 6)
                                let span = max(1.0, viewEnd - viewStart)

                                // Recording segments
                                for seg in daySegs {
                                    let s = Double(seg.start)
                                    let e = Double(seg.end)
                                    if e < viewStart || s > viewEnd { continue }
                                    let x0 = (max(s, viewStart) - viewStart) / span * size.width
                                    let x1 = (min(e, viewEnd) - viewStart) / span * size.width
                                    let rect = CGRect(x: x0, y: 4, width: max(1.5, x1 - x0), height: barH)
                                    let color: Color = seg.type == 2
                                        ? Color(red: 0.96, green: 0.34, blue: 0.34)
                                        : (seg.type == 1 ? Color(red: 0.96, green: 0.72, blue: 0.24) : Color(red: 0.22, green: 0.80, blue: 0.46))
                                    ctx.fill(Path(roundedRect: rect, cornerRadius: 1.5), with: .color(color.opacity(0.86)))
                                }

                                // Divider above tick strip
                                let divY = 4 + barH + 1
                                var divPath = Path()
                                divPath.move(to: CGPoint(x: 0, y: divY))
                                divPath.addLine(to: CGPoint(x: size.width, y: divY))
                                ctx.stroke(divPath, with: .color(Color.white.opacity(0.10)), lineWidth: 0.8)

                                // Aligned major & minor ticks
                                let minorStep = Double(zp.minor)
                                let firstOffset = max(0, Int(floor((viewStart - Double(bounds.start)) / minorStep))) * zp.minor
                                var offset = firstOffset
                                while Double(bounds.start + offset) <= viewEnd + minorStep {
                                    let ts = bounds.start + offset
                                    if Double(ts) >= viewStart && Double(ts) <= viewEnd && ts >= bounds.start && ts <= bounds.end {
                                        let x = (Double(ts) - viewStart) / span * size.width
                                        let isMajor = (offset % zp.major) == 0
                                        var tick = Path()
                                        if isMajor {
                                            tick.move(to: CGPoint(x: x, y: divY))
                                            tick.addLine(to: CGPoint(x: x, y: divY + 7))
                                            ctx.stroke(tick, with: .color(Color.white.opacity(0.45)), lineWidth: 1)
                                            let lbl = offset >= 86400 ? "24:00" : formatTick(ts, showSeconds: zp.showSeconds)
                                            let txt = Text(lbl)
                                                .font(.system(size: 8.5, weight: .medium, design: .monospaced))
                                                .foregroundColor(Color.white.opacity(0.68))
                                            ctx.draw(txt, at: CGPoint(x: min(max(22, x), size.width - 22), y: divY + 12), anchor: .center)
                                        } else {
                                            tick.move(to: CGPoint(x: x, y: divY))
                                            tick.addLine(to: CGPoint(x: x, y: divY + 4))
                                            ctx.stroke(tick, with: .color(Color.white.opacity(0.20)), lineWidth: 0.7)
                                        }
                                    }
                                    offset += zp.minor
                                }
                            }
                            .clipShape(RoundedRectangle(cornerRadius: 8))

                            // Fixed precision center needle
                            VStack(spacing: 0) {
                                Image(systemName: "arrowtriangle.down.fill")
                                    .font(.system(size: 7))
                                    .foregroundColor(Color(red: 0.25, green: 0.92, blue: 0.62))
                                Rectangle()
                                    .fill(Color.white)
                                    .frame(width: 2)
                                    .shadow(color: .black.opacity(0.65), radius: 2)
                            }
                            .allowsHitTesting(false)
                        }
                        .contentShape(Rectangle())
                        .gesture(
                            DragGesture(minimumDistance: 0)
                                .onChanged { val in
                                    if dragStartCenter == nil {
                                        dragStartCenter = centerVal
                                    }
                                    let base = dragStartCenter ?? centerVal
                                    // Pan ruler: drag right -> move backward in time, drag left -> forward
                                    let dt = -(Double(val.translation.width) / Double(w)) * zp.span
                                    let nextCenter = clampedCenter(base + dt, bounds: bounds)
                                    viewCenterTS = nextCenter
                                    scrubTS = Int(round(nextCenter))
                                }
                                .onEnded { val in
                                    let base = dragStartCenter ?? centerVal
                                    dragStartCenter = nil
                                    let moved = abs(val.translation.width) > 4
                                    let raw: Int
                                    if moved {
                                        let dt = -(Double(val.translation.width) / Double(w)) * zp.span
                                        let nextCenter = clampedCenter(base + dt, bounds: bounds)
                                        viewCenterTS = nextCenter
                                        raw = Int(round(nextCenter))
                                    } else {
                                        // Tap directly jumps that point to center
                                        let tapFrac = max(0.0, min(1.0, Double(val.location.x) / Double(w)))
                                        let tapTS = clampedCenter(viewStart + tapFrac * zp.span, bounds: bounds)
                                        viewCenterTS = tapTS
                                        raw = Int(round(tapTS))
                                    }
                                    scrubTS = nil
                                    let target = snapToNearestSegment(raw, in: daySegs)
                                    viewCenterTS = Double(target)
                                    Task { await store.seekSDPlayback(to: target) }
                                }
                        )
                        .simultaneousGesture(
                            MagnificationGesture()
                                .onChanged { scale in
                                    if pinchBaseSpan == nil {
                                        pinchBaseSpan = zp.span
                                    }
                                    let desired = (pinchBaseSpan ?? zp.span) / Double(max(0.25, scale))
                                    if let bestIdx = Self.zoomPresets.indices.min(by: { abs(Self.zoomPresets[$0].span - desired) < abs(Self.zoomPresets[$1].span - desired) }) {
                                        zoomIndex = bestIdx
                                    }
                                }
                                .onEnded { _ in
                                    pinchBaseSpan = nil
                                }
                        )
                    }
                    .frame(height: 58)
                }
                .padding(.horizontal, 14)
                .padding(.bottom, 8)
                .onAppear {
                    ensureInitialCenter(bounds: bounds, segs: daySegs)
                }
                .onChange(of: store.sdSelectedDay) { _, _ in
                    viewCenterTS = 0
                    if let nb = store.sdSelectedDayBounds() {
                        ensureInitialCenter(bounds: nb, segs: store.sdSegmentsForSelectedDay())
                    }
                }
                .onChange(of: store.sdCurrentTS) { _, newTS in
                    if scrubTS == nil && dragStartCenter == nil && newTS >= bounds.start && newTS <= bounds.end {
                        viewCenterTS = Double(newTS)
                    }
                }
                .sheet(isPresented: $showJumpPicker) {
                    NavigationStack {
                        VStack(spacing: 16) {
                            Text("精确跳转时间 (\(store.sdSelectedDay))")
                                .font(.headline)
                                .foregroundColor(.white)
                                .padding(.top, 12)

                            HStack(spacing: 0) {
                                Picker("时", selection: $jumpHour) {
                                    ForEach(0..<24, id: \.self) { h in
                                        Text(String(format: "%02d 时", h)).tag(h)
                                    }
                                }
                                .pickerStyle(.wheel)
                                Picker("分", selection: $jumpMinute) {
                                    ForEach(0..<60, id: \.self) { m in
                                        Text(String(format: "%02d 分", m)).tag(m)
                                    }
                                }
                                .pickerStyle(.wheel)
                                Picker("秒", selection: $jumpSecond) {
                                    ForEach(0..<60, id: \.self) { s in
                                        Text(String(format: "%02d 秒", s)).tag(s)
                                    }
                                }
                                .pickerStyle(.wheel)
                            }
                            .frame(height: 170)

                            Button {
                                let startDate = Date(timeIntervalSince1970: TimeInterval(bounds.start))
                                let fallbackTS = bounds.start + jumpHour * 3600 + jumpMinute * 60 + jumpSecond
                                let resolvedTS: Int
                                if let rawDate = Calendar.current.date(bySettingHour: jumpHour, minute: jumpMinute, second: jumpSecond, of: startDate) {
                                    resolvedTS = Int(rawDate.timeIntervalSince1970)
                                } else {
                                    resolvedTS = fallbackTS
                                }
                                let raw = max(bounds.start, min(bounds.end - 1, resolvedTS))
                                let target = snapToNearestSegment(raw, in: daySegs)
                                viewCenterTS = Double(target)
                                showJumpPicker = false
                                Task { await store.seekSDPlayback(to: target) }
                            } label: {
                                Text(String(format: "跳转到 %02d:%02d:%02d", jumpHour, jumpMinute, jumpSecond))
                                    .font(.system(size: 15, weight: .semibold, design: .monospaced))
                                    .foregroundColor(.black)
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 12)
                                    .background(Color(red: 0.25, green: 0.88, blue: 0.58), in: RoundedRectangle(cornerRadius: 12))
                            }
                            .padding(.horizontal, 18)
                            Spacer()
                        }
                        .background(Color(red: 0.06, green: 0.07, blue: 0.08))
                        .toolbar {
                            ToolbarItem(placement: .cancellationAction) {
                                Button("取消") { showJumpPicker = false }
                            }
                        }
                    }
                    .presentationDetents([.height(330)])
                    .preferredColorScheme(.dark)
                }
            }

            // Recent segments list for precise tapping
            if daySegs.isEmpty {
                Spacer()
                if !store.sdLoadingTimeline && !store.sdError.isEmpty {
                    Text(store.sdError)
                        .font(.caption)
                        .foregroundColor(.secondary)
                        .padding()
                }
                Spacer()
            } else {
                List(daySegs.reversed()) { seg in
                    Button {
                        Task { await store.seekSDPlayback(to: seg.start) }
                    } label: {
                        HStack(spacing: 10) {
                            Circle()
                                .fill(seg.type == 2 ? Color.red : (seg.type == 1 ? Color.orange : Color(red: 0.22, green: 0.80, blue: 0.46)))
                                .frame(width: 7, height: 7)
                            Text("\(formatTS(seg.start)) – \(formatTS(seg.end))")
                                .font(.system(size: 13, weight: .medium, design: .monospaced))
                                .foregroundColor(.white)
                            Spacer()
                            Text(seg.type == 2 ? "告警" : (seg.type == 1 ? "移动" : "常规"))
                                .font(.caption2)
                                .foregroundColor(.secondary)
                            Text("\(seg.duration)s")
                                .font(.caption2.monospaced())
                                .foregroundColor(.secondary)
                        }
                    }
                }
                .listStyle(.plain)
            }
        }
    }

    private var localClipsBody: some View {
        VStack(spacing: 0) {
            if let avp = store.playbackPlayer, let clip = store.selectedClip {
                VideoPlayer(player: avp)
                    .frame(height: 240)
                    .background(Color.black)
                HStack {
                    Text(clip.name).font(.caption).lineLimit(1)
                    Spacer()
                    ForEach([Float(1), Float(2), Float(4)], id: \.self) { r in
                        Button("\(Int(r))x") {
                            store.playbackRate = r
                            avp.rate = r
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.mini)
                    }
                }
                .padding(10)
            }

            if store.clips.isEmpty {
                VStack(spacing: 8) {
                    Image(systemName: "film")
                        .font(.system(size: 28, weight: .light))
                        .foregroundColor(.secondary)
                    Text("暂无本地录像片段").foregroundColor(.secondary)
                    Text("点击监控画面的录像按钮即可零耗电无损录制 MP4")
                        .font(.caption)
                        .foregroundColor(.secondary.opacity(0.7))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                List(store.clips) { clip in
                    Button {
                        store.playClip(clip)
                    } label: {
                        HStack {
                            Image(systemName: "play.circle.fill")
                                .foregroundColor(.white)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(clip.name).font(.subheadline).lineLimit(1)
                                Text(clip.date.formatted(date: .abbreviated, time: .shortened))
                                    .font(.caption2)
                                    .foregroundColor(.secondary)
                            }
                            Spacer()
                            Text(ByteCountFormatter.string(fromByteCount: clip.sizeBytes, countStyle: .file))
                                .font(.caption2.monospaced())
                                .foregroundColor(.secondary)
                        }
                    }
                }
                .listStyle(.plain)
            }
        }
    }
}
