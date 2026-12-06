import AVKit
import SafariServices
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
            if self.displayLayer.superlayer === self.layer {
                self.displayLayer.removeFromSuperlayer()
            }
            self.displayLayer = newLayer
        }
        if newLayer.superlayer !== self.layer {
            newLayer.removeFromSuperlayer()
            self.layer.addSublayer(newLayer)
        }
        syncFrame()
    }

    private func syncFrame() {
        guard bounds.width > 0, bounds.height > 0 else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        if displayLayer.frame != bounds {
            displayLayer.frame = bounds
        }
        CATransaction.commit()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        syncFrame()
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
            stageText: "连接中…",
            phaseStartedAt: CFAbsoluteTimeGetCurrent()
        )
    }

    var body: some View {
        if !stats.connected {
            let stage = stats.stageText.isEmpty ? stats.statusText : stats.stageText
            Group {
                if !stats.isError && stats.progress > 0 && stats.progress < 100 {
                    TimelineView(.periodic(from: .now, by: 0.25)) { _ in
                        let pct = smoothLoadingPercent(
                            base: stats.progress,
                            phaseStartedAt: stats.phaseStartedAt,
                            isError: false,
                            now: CFAbsoluteTimeGetCurrent()
                        )
                        ZStack {
                            Color.black.opacity(0.76)
                            IOSLoadingProgressCard(
                                percent: pct,
                                title: camName,
                                stageText: stage,
                                isError: false,
                                isCompact: isCompact
                            )
                        }
                    }
                } else {
                    ZStack {
                        Color.black.opacity(0.76)
                        IOSLoadingProgressCard(
                            percent: stats.isError ? 0 : stats.progress,
                            title: camName,
                            stageText: stage,
                            isError: stats.isError,
                            isCompact: isCompact
                        )
                    }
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
            let stage = telemetry.stageText.isEmpty ? telemetry.statusText : telemetry.stageText
            Group {
                if !telemetry.isError && telemetry.progress > 0 && telemetry.progress < 100 {
                    TimelineView(.periodic(from: .now, by: 0.25)) { _ in
                        let pct = smoothLoadingPercent(
                            base: telemetry.progress,
                            phaseStartedAt: telemetry.phaseStartedAt,
                            isError: false,
                            now: CFAbsoluteTimeGetCurrent()
                        )
                        ZStack {
                            Color.black.opacity(0.74)
                            IOSLoadingProgressCard(
                                percent: pct,
                                title: title,
                                stageText: stage,
                                isError: false,
                                isCompact: isCompact
                            )
                        }
                    }
                } else {
                    ZStack {
                        Color.black.opacity(0.74)
                        IOSLoadingProgressCard(
                            percent: telemetry.isError ? 0 : telemetry.progress,
                            title: title,
                            stageText: stage,
                            isError: telemetry.isError,
                            isCompact: isCompact
                        )
                    }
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
                Text(stats.statusText)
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
    var floatingTopInset: CGFloat = 0
    var floatingBottomInset: CGFloat = 0
    var recBorderTopInset: CGFloat = 0
    var recBorderBottomInset: CGFloat = 0

    @State private var zoomScale: CGFloat = 1.0
    @State private var lastZoomScale: CGFloat = 1.0
    @State private var panOffset: CGSize = .zero
    @State private var lastPanOffset: CGSize = .zero

    private var isRec: Bool { store.recordingStreams.contains(cam.id) }
    private var isPaused: Bool { store.isPaused(cam.id) }
    private var isMuted: Bool { store.isMuted(cam.id) }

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
                            if !isMaximized && store.showHUD && store.showInlineTimeline && store.inlineFocusCameraID != cam.id {
                                store.inlineSDCameraID = cam.id
                                Task { await store.ensureInlineSDTimeline(for: cam.id) }
                                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                return
                            }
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
                            .background(Color.black.opacity(0.68), in: Capsule())
                            .overlay(Capsule().strokeBorder(Color.white.opacity(0.16), lineWidth: 0.6))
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
                                        .background(Color.black.opacity(0.68), in: Capsule())
                                        .overlay(Capsule().strokeBorder(Color.white.opacity(0.18), lineWidth: 0.6))
                                }
                                tileBtn(
                                    isMuted ? "speaker.slash.fill" : "speaker.wave.2.fill",
                                    tint: isMuted ? .white.opacity(0.85) : Color(red: 0.22, green: 0.80, blue: 0.46)
                                ) { store.toggleMute(cam.id) }
                                tileBtn("pause.fill") { store.pauseStream(cam.id) }
                                tileBtn("camera") { Task { await store.takeSnapshot(cam.id) } }
                                tileBtn(isRec ? "stop.circle.fill" : "record.circle", tint: isRec ? .red : .white) {
                                    store.toggleRecording(cam.id)
                                }
                                tileBtn("arrow.clockwise") { store.reconnect(cam.id) }
                                tileBtn("arrow.down.right.and.arrow.up.left") {
                                    withAnimation(.easeOut(duration: 0.2)) {
                                        zoomScale = 1.0
                                        lastZoomScale = 1.0
                                        panOffset = .zero
                                        lastPanOffset = .zero
                                        if store.maximizedStream != nil {
                                            store.toggleMaximize(cam.id)
                                        } else if store.layoutMode == .single {
                                            store.setLayout(.grid4)
                                        }
                                    }
                                }
                            }
                        } else if store.showHUD && isSubTile {
                            HStack(spacing: 6) {
                                Button {
                                    store.pauseStream(cam.id)
                                } label: {
                                    Image(systemName: "pause.fill")
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundColor(.white)
                                        .frame(width: 32, height: 32)
                                        .background(Color.black.opacity(0.68), in: Circle())
                                        .overlay(Circle().strokeBorder(Color.white.opacity(0.28), lineWidth: 0.9))
                                }
                                .buttonStyle(.plain)

                                Button {
                                    withAnimation(.easeOut(duration: 0.2)) {
                                        store.toggleMaximize(cam.id)
                                    }
                                } label: {
                                    Image(systemName: "arrow.up.left.and.arrow.down.right")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundColor(.white.opacity(0.92))
                                        .frame(width: 30, height: 30)
                                        .background(Color.black.opacity(0.65), in: Circle())
                                        .overlay(Circle().strokeBorder(Color.white.opacity(0.22), lineWidth: 0.8))
                                }
                                .buttonStyle(.plain)
                            }
                        } else if store.showHUD && !isMaximized && store.layoutMode == .grid4 {
                            HStack(spacing: 6) {
                                Button {
                                    store.pauseStream(cam.id)
                                } label: {
                                    Image(systemName: "pause.fill")
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundColor(.white)
                                        .frame(width: 32, height: 32)
                                        .background(Color.black.opacity(0.68), in: Circle())
                                        .overlay(Circle().strokeBorder(Color.white.opacity(0.28), lineWidth: 0.9))
                                }
                                .buttonStyle(.plain)

                                Button {
                                    withAnimation(.easeOut(duration: 0.2)) {
                                        store.toggleMaximize(cam.id)
                                    }
                                } label: {
                                    Image(systemName: "arrow.up.left.and.arrow.down.right")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundColor(.white.opacity(0.92))
                                        .frame(width: 30, height: 30)
                                        .background(Color.black.opacity(0.65), in: Circle())
                                        .overlay(Circle().strokeBorder(Color.white.opacity(0.22), lineWidth: 0.8))
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                    .padding(.horizontal, isSubTile ? 6 : 8)
                    .padding(.bottom, 8)
                    .padding(.top, floatingTopInset > 0 ? floatingTopInset : (isSubTile ? 6 : 8))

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
                                    tileBtn(
                                        isMuted ? "speaker.slash.fill" : "speaker.wave.2.fill",
                                        tint: isMuted ? .white.opacity(0.85) : Color(red: 0.22, green: 0.80, blue: 0.46)
                                    ) {
                                        store.toggleMute(cam.id)
                                    }
                                    if store.layoutMode != .grid4 {
                                        tileBtn("pause.fill", tint: .white) {
                                            store.pauseStream(cam.id)
                                        }
                                    }
                                    tileBtn("camera") { Task { await store.takeSnapshot(cam.id) } }
                                    tileBtn(isRec ? "stop.circle.fill" : "record.circle", tint: isRec ? .red : .white.opacity(0.85)) {
                                        store.toggleRecording(cam.id)
                                    }
                                    if store.layoutMode != .grid4 {
                                        tileBtn("arrow.up.left.and.arrow.down.right", tint: .white.opacity(0.9)) {
                                            withAnimation(.easeOut(duration: 0.2)) {
                                                store.toggleMaximize(cam.id)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        .padding(.horizontal, isSubTile ? 6 : 8)
                        .padding(.bottom, floatingBottomInset > 0 ? floatingBottomInset : 7)
                    }
                }
            }
        }
        .overlay(
            Rectangle()
                .strokeBorder(
                    isRec ? Color.clear : (isMaximized ? Color.clear : (isPrimary && store.layoutMode == .hero ? Color.white.opacity(0.28) : Color.white.opacity(0.08))),
                    lineWidth: isPrimary && store.layoutMode == .hero ? 1.0 : 0.5
                )
        )
        .overlay(
            Group {
                if isRec {
                    Rectangle()
                        .strokeBorder(Color(red: 0.96, green: 0.24, blue: 0.24).opacity(0.92), lineWidth: 2.0)
                        .padding(.top, recBorderTopInset)
                        .padding(.bottom, recBorderBottomInset)
                        .allowsHitTesting(false)
                }
            }
        )
        .clipped()
        .onChange(of: isMaximized) { maxNow in
            if !maxNow {
                zoomScale = 1.0
                lastZoomScale = 1.0
                panOffset = .zero
                lastPanOffset = .zero
            }
        }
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
                Label(isPaused ? "继续播放" : "暂停播放", systemImage: isPaused ? "play.fill" : "pause.fill")
            }
            Button {
                store.toggleMute(cam.id)
            } label: {
                Label(isMuted ? "开启声音" : "静音", systemImage: isMuted ? "speaker.wave.2.fill" : "speaker.slash.fill")
            }
            Button {
                if !isPrimary && store.maximizedStream == nil {
                    store.promotePrimary(cam.id, notify: false)
                }
                withAnimation(.easeOut(duration: 0.16)) {
                    store.showPTZJoystick = true
                }
            } label: {
                Label("云台摇杆", systemImage: "circle.grid.cross.fill")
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
                .background(Color(red: 0.08, green: 0.09, blue: 0.11).opacity(0.76), in: Circle())
                .overlay(Circle().strokeBorder(Color.white.opacity(0.18), lineWidth: 0.7))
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

    private struct TilePlacement {
        let rect: CGRect
        let visible: Bool
        let isMaximized: Bool
        let isPrimary: Bool
        let isSubTile: Bool
        let zIndex: Double
    }

    var body: some View {
        GeometryReader { geo in
            let isLandscape = geo.size.width > geo.size.height
            let isPad = UIDevice.current.userInterfaceIdiom == .pad
            let isCompactLandscape = isLandscape && !isPad
            let floatingHUD = isCompactLandscape || store.maximizedStream != nil || store.layoutMode == .single
            let showInlineBar = store.showHUD && store.showInlineTimeline && !store.cameras.isEmpty
            let showCamStrip = store.showHUD && !isCompactLandscape && !store.cameras.isEmpty && store.maximizedStream == nil
            let topBarH: CGFloat = isLandscape ? 40 : 44
            let inlineBarH: CGFloat = 80
            let camStripH: CGFloat = 46
            let topInset: CGFloat = (!floatingHUD && store.showHUD) ? topBarH : 0
            let bottomInset: CGFloat = !floatingHUD
                ? ((showInlineBar ? inlineBarH : 0) + (showCamStrip ? camStripH : 0))
                : 0
            let floatingTop: CGFloat = (floatingHUD && store.showHUD) ? (topBarH + 6) : 0
            let floatingBottom: CGFloat = (floatingHUD && showInlineBar) ? (inlineBarH + 8) : 0
            let recFloatingTop: CGFloat = (floatingHUD && store.showHUD) ? topBarH : 0
            let recFloatingBottom: CGFloat = (floatingHUD && showInlineBar) ? inlineBarH : 0
            let stageSize = CGSize(
                width: max(1, geo.size.width),
                height: max(1, geo.size.height - topInset - bottomInset)
            )

            ZStack(alignment: .bottom) {
                Color.black.ignoresSafeArea()

                // Single persistent zero-reparent stage: toggling fullscreen, switching layouts,
                // rotating, or toggling HUD NEVER destroys IOSLayerHostView or detaches AVSampleBufferDisplayLayer!
                ZStack(alignment: .topLeading) {
                    Color.black
                    persistentStage(
                        size: stageSize,
                        isLandscape: isLandscape,
                        floatingTop: floatingTop,
                        floatingBottom: floatingBottom,
                        recFloatingTop: recFloatingTop,
                        recFloatingBottom: recFloatingBottom
                    )
                        .frame(width: stageSize.width, height: stageSize.height)
                        .offset(y: topInset)
                }
                .frame(width: geo.size.width, height: geo.size.height, alignment: .topLeading)

                VStack(spacing: 0) {
                    if store.showHUD {
                        topToolbar(isLandscape: isLandscape)
                            .frame(height: topBarH)
                            .clipped()
                            .transition(.opacity)
                    }
                    Spacer(minLength: 0)
                    if showInlineBar {
                        IOSInlinePlaybackBar(store: store, isFloating: floatingHUD)
                            .frame(height: inlineBarH)
                            .clipped()
                            .transition(.move(edge: .bottom).combined(with: .opacity))
                    }
                    if showCamStrip {
                        bottomCameraStrip
                            .frame(height: camStripH)
                            .clipped()
                            .transition(.opacity)
                    }
                }

                if store.showHUD && store.showPTZJoystick && !store.inlineFocusCameraID.isEmpty {
                    HStack {
                        Spacer(minLength: 0)
                        IOSPTZJoystickOverlay(store: store)
                    }
                    .padding(.trailing, 14)
                    .padding(.bottom, (showInlineBar ? 92 : 12) + (showCamStrip ? 46 : 0))
                    .transition(.scale(scale: 0.92).combined(with: .opacity))
                }

                if !store.toastMessage.isEmpty {
                    Text(store.toastMessage)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundColor(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(Color(red: 0.10, green: 0.11, blue: 0.13).opacity(0.92), in: Capsule())
                        .overlay(Capsule().strokeBorder(Color.white.opacity(0.16), lineWidth: 0.7))
                        .padding(.bottom, showInlineBar ? (showCamStrip ? 132 : 94) : (isLandscape ? 16 : 64))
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
        .sheet(isPresented: $store.showCloudEventsSheet) {
            IOSCloudEventsSheet(store: store)
        }
        .onChange(of: store.showPlaybackSheet) { shown in
            if shown { store.pauseLiveForModalSheet() } else { store.resumeLiveAfterModalSheet() }
        }
        .onChange(of: store.showCloudEventsSheet) { shown in
            if shown { store.pauseLiveForModalSheet() } else { store.resumeLiveAfterModalSheet() }
        }
    }

    private func computePlacements(cams: [CameraItem], size: CGSize, isLandscape: Bool) -> [String: TilePlacement] {
        var gridRects: [String: (rect: CGRect, isPrimary: Bool, isSubTile: Bool, isSingleLike: Bool)] = [:]
        let w = max(1, size.width)
        let h = max(1, size.height)

        switch store.layoutMode {
        case .single:
            if let first = cams.first {
                gridRects[first.id] = (CGRect(x: 0, y: 0, width: w, height: h), true, false, true)
            }
        case .stack2:
            let shown = Array(cams.prefix(2))
            let n = max(1, shown.count)
            for (idx, cam) in shown.enumerated() {
                if isLandscape {
                    let cw = (w - CGFloat(n - 1)) / CGFloat(n)
                    let r = CGRect(x: CGFloat(idx) * (cw + 1), y: 0, width: cw, height: h)
                    gridRects[cam.id] = (r, idx == 0, false, n == 1)
                } else {
                    let ch = (h - CGFloat(n - 1)) / CGFloat(n)
                    let r = CGRect(x: 0, y: CGFloat(idx) * (ch + 1), width: w, height: ch)
                    gridRects[cam.id] = (r, idx == 0, false, n == 1)
                }
            }
        case .hero:
            if cams.count <= 1, let first = cams.first {
                gridRects[first.id] = (CGRect(x: 0, y: 0, width: w, height: h), true, false, true)
            } else if !cams.isEmpty {
                let subs = Array(cams.dropFirst().prefix(3))
                let subCount = max(1, subs.count)
                if isLandscape {
                    let pw = w * 0.72
                    let sw = max(1, w - pw - 1)
                    gridRects[cams[0].id] = (CGRect(x: 0, y: 0, width: pw, height: h), true, false, false)
                    let sh = (h - CGFloat(subCount - 1)) / CGFloat(subCount)
                    for (idx, cam) in subs.enumerated() {
                        let r = CGRect(x: pw + 1, y: CGFloat(idx) * (sh + 1), width: sw, height: sh)
                        gridRects[cam.id] = (r, false, true, false)
                    }
                } else {
                    let ph = h * 0.62
                    let sh = max(1, h - ph - 1)
                    gridRects[cams[0].id] = (CGRect(x: 0, y: 0, width: w, height: ph), true, false, false)
                    let sw = (w - CGFloat(subCount - 1)) / CGFloat(subCount)
                    for (idx, cam) in subs.enumerated() {
                        let r = CGRect(x: CGFloat(idx) * (sw + 1), y: ph + 1, width: sw, height: sh)
                        gridRects[cam.id] = (r, false, true, false)
                    }
                }
            }
        case .grid4:
            let shown = Array(cams.prefix(4))
            let cols = shown.count <= 1 ? 1 : (isLandscape ? 2 : (shown.count <= 2 ? 1 : 2))
            let rows = max(1, Int(ceil(Double(shown.count) / Double(cols))))
            let cw = max(80, (w - CGFloat(cols - 1)) / CGFloat(cols))
            let ch = max(80, (h - CGFloat(rows - 1)) / CGFloat(rows))
            for (idx, cam) in shown.enumerated() {
                let rIdx = idx / cols
                let cIdx = idx % cols
                let rect = CGRect(
                    x: CGFloat(cIdx) * (cw + 1),
                    y: CGFloat(rIdx) * (ch + 1),
                    width: cw,
                    height: ch
                )
                gridRects[cam.id] = (rect, idx == 0, false, shown.count == 1)
            }
        }

        let maxID = store.maximizedStream.flatMap { id in cams.contains(where: { $0.id == id }) ? id : nil }
        var out: [String: TilePlacement] = [:]
        let fallbackRect = CGRect(x: 0, y: 0, width: max(80, w / 2), height: max(80, h / 2))

        for cam in cams {
            if let maxID {
                if cam.id == maxID {
                    out[cam.id] = TilePlacement(
                        rect: CGRect(x: 0, y: 0, width: w, height: h),
                        visible: true,
                        isMaximized: true,
                        isPrimary: true,
                        isSubTile: false,
                        zIndex: 10
                    )
                } else {
                    let base = gridRects[cam.id]?.rect ?? fallbackRect
                    out[cam.id] = TilePlacement(
                        rect: base,
                        visible: false,
                        isMaximized: false,
                        isPrimary: false,
                        isSubTile: false,
                        zIndex: 0
                    )
                }
            } else if let g = gridRects[cam.id] {
                out[cam.id] = TilePlacement(
                    rect: g.rect,
                    visible: true,
                    isMaximized: g.isSingleLike,
                    isPrimary: g.isPrimary,
                    isSubTile: g.isSubTile,
                    zIndex: g.isPrimary ? 2 : 1
                )
            } else {
                out[cam.id] = TilePlacement(
                    rect: fallbackRect,
                    visible: false,
                    isMaximized: false,
                    isPrimary: false,
                    isSubTile: false,
                    zIndex: 0
                )
            }
        }
        return out
    }

    @ViewBuilder
    private func persistentStage(
        size: CGSize,
        isLandscape: Bool,
        floatingTop: CGFloat,
        floatingBottom: CGFloat,
        recFloatingTop: CGFloat,
        recFloatingBottom: CGFloat
    ) -> some View {
        if activeCams.isEmpty {
            emptyState
        } else {
            let placements = computePlacements(cams: activeCams, size: size, isLandscape: isLandscape)
            ZStack(alignment: .topLeading) {
                ForEach(activeCams) { cam in
                    let p = placements[cam.id] ?? TilePlacement(
                        rect: CGRect(x: 0, y: 0, width: max(1, size.width), height: max(1, size.height)),
                        visible: false,
                        isMaximized: false,
                        isPrimary: false,
                        isSubTile: false,
                        zIndex: 0
                    )
                    let atTopEdge = p.rect.minY <= 2
                    let atBottomEdge = p.rect.maxY >= size.height - 2
                    let tileTopInset: CGFloat = atTopEdge ? floatingTop : 0
                    let tileBottomInset: CGFloat = atBottomEdge ? floatingBottom : 0
                    let recTopInset: CGFloat = atTopEdge ? recFloatingTop : 0
                    let recBottomInset: CGFloat = atBottomEdge ? recFloatingBottom : 0
                    IOSCameraTileView(
                        store: store,
                        cam: cam,
                        isMaximized: p.isMaximized,
                        isPrimary: p.isPrimary,
                        isSubTile: p.isSubTile,
                        floatingTopInset: tileTopInset,
                        floatingBottomInset: tileBottomInset,
                        recBorderTopInset: recTopInset,
                        recBorderBottomInset: recBottomInset
                    )
                    .frame(width: max(1, p.rect.width), height: max(1, p.rect.height))
                    .position(x: p.rect.midX, y: p.rect.midY)
                    .opacity(p.visible ? 1.0 : 0.0)
                    .allowsHitTesting(p.visible)
                    .zIndex(p.zIndex)
                }
            }
            .frame(width: size.width, height: size.height, alignment: .topLeading)
            .clipped()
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
                withAnimation(.easeOut(duration: 0.16)) {
                    store.showInlineTimeline.toggle()
                }
                if store.showInlineTimeline {
                    let focusID = store.inlineFocusCameraID
                    if !focusID.isEmpty {
                        Task { await store.ensureInlineSDTimeline(for: focusID) }
                    }
                }
            } label: {
                Image(systemName: "clock.arrow.circlepath")
                    .font(.system(size: 12))
                    .foregroundColor(store.showInlineTimeline ? Color(red: 0.96, green: 0.52, blue: 0.20) : .white.opacity(0.85))
                    .frame(width: 26, height: 26)
                    .background(store.showInlineTimeline ? Color(red: 0.96, green: 0.52, blue: 0.20).opacity(0.18) : Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 7))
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

    private var bottomCameraStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(store.cameras) { cam in
                    let on = store.activeStreams.contains(cam.id)
                    let isMain = store.activeStreams.first == cam.id
                    let paused = store.isPaused(cam.id)
                    Button {
                        if cam.isDoorbell {
                            store.openCloudEvents(for: cam)
                        } else {
                            store.toggleCamera(cam.id)
                        }
                    } label: {
                        HStack(spacing: 5) {
                            if cam.isDoorbell {
                                Image(systemName: "bell.fill")
                                    .font(.system(size: 10, weight: .semibold))
                                    .foregroundColor(Color(red: 0.96, green: 0.65, blue: 0.14))
                            } else {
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
                            }
                            Text(cam.name)
                                .font(.system(size: 11.5, weight: (on || cam.isDoorbell) ? .semibold : .regular))
                                .foregroundColor(cam.isDoorbell ? .white.opacity(0.92) : (on ? .white : .white.opacity(0.55)))
                                .lineLimit(1)
                            if cam.isDoorbell {
                                Text("录像")
                                    .font(.system(size: 9, weight: .semibold))
                                    .foregroundColor(Color(red: 0.96, green: 0.65, blue: 0.14))
                                    .padding(.horizontal, 4)
                                    .padding(.vertical, 1)
                                    .background(Color(red: 0.96, green: 0.65, blue: 0.14).opacity(0.16), in: RoundedRectangle(cornerRadius: 3))
                            }
                        }
                        .padding(.horizontal, 11)
                        .padding(.vertical, 7)
                        .background(
                            cam.isDoorbell
                                ? Color(red: 0.96, green: 0.65, blue: 0.14).opacity(0.12)
                                : (on ? Color.white.opacity(0.14) : Color.white.opacity(0.05)),
                            in: Capsule()
                        )
                        .overlay(
                            Capsule().strokeBorder(
                                cam.isDoorbell
                                    ? Color(red: 0.96, green: 0.65, blue: 0.14).opacity(0.35)
                                    : (isMain && on ? Color.white.opacity(0.45) : Color.clear),
                                lineWidth: 0.8
                            )
                        )
                    }
                    .buttonStyle(.plain)
                    .contextMenu {
                        if cam.isDoorbell {
                            Button {
                                store.openCloudEvents(for: cam)
                            } label: {
                                Label("查看门铃录像", systemImage: "bell.badge.fill")
                            }
                        } else {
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
                                    Label(paused ? "继续播放" : "暂停播放", systemImage: paused ? "play.fill" : "pause.fill")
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
                            Button {
                                store.openCloudEvents(for: cam)
                            } label: {
                                Label("查看云端事件录像", systemImage: "film.stack")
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
                    Text(store.cameras.isEmpty ? "还没有摄像机" : "在下方选择要看的摄像机")
                        .font(.system(size: 14))
                        .foregroundColor(.white.opacity(0.6))
                    if store.cameras.isEmpty {
                        Button("登录小米账号") { store.showLoginSheet = true }
                            .buttonStyle(.borderedProminent)
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

// MARK: - Login & Playback Sheets

private struct IOSSafariAuthSheet: UIViewControllerRepresentable {
    let url: URL

    func makeUIViewController(context: Context) -> SFSafariViewController {
        let vc = SFSafariViewController(url: url)
        vc.dismissButtonStyle = .close
        vc.preferredBarTintColor = UIColor(red: 0.10, green: 0.11, blue: 0.13, alpha: 1.0)
        vc.preferredControlTintColor = UIColor(red: 0.41, green: 0.60, blue: 1.0, alpha: 1.0)
        return vc
    }

    func updateUIViewController(_ uiViewController: SFSafariViewController, context: Context) {}
}

private struct IOSXiaomiAuthSection: View {
    @ObservedObject var store: IOSAppStore
    @Binding var loginTab: Int
    @Binding var uid: String
    @Binding var token: String
    var onSubmitManual: () -> Void

    var body: some View {
        Section("登录小米账号") {
            Picker("登录方式", selection: $loginTab) {
                Text("本机一键登录").tag(0)
                Text("扫码登录").tag(1)
                Text("手动 Token").tag(2)
            }
            .pickerStyle(.segmented)

            if loginTab == 0 {
                webTab
            } else if loginTab == 1 {
                qrTab
            } else {
                manualTab
            }

            if loginTab != 2 {
                statusFooter
            }
        }
    }

    private var webTab: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("点击下方按钮在系统安全浏览器中打开小米官方 account.xiaomi.com 授权页，登录并点击「确认登录」即可自动同步摄像机，密码绝不经过任何第三方服务器。")
                .font(.caption)
                .foregroundColor(.secondary)

            if store.qrLoginLoading {
                HStack(spacing: 8) {
                    ProgressView()
                    Text(store.qrStatusText.isEmpty ? "正在准备小米官方授权页…" : store.qrStatusText)
                        .font(.caption)
                        .foregroundColor(.secondary)
                }
                .frame(maxWidth: .infinity, alignment: .center)
                .padding(.vertical, 6)
            } else {
                Button {
                    if store.qrLoginURL != nil {
                        store.showXiaomiWebAuth = true
                    } else {
                        store.startXiaomiOfficialLogin()
                    }
                } label: {
                    Label("打开小米官方登录页", systemImage: "lock.shield.fill")
                        .font(.subheadline.weight(.semibold))
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .disabled(store.qrLoginURL == nil)
            }
        }
        .padding(.vertical, 4)
    }

    private var qrTab: some View {
        VStack(spacing: 10) {
            Text("适合 iPad 或使用另一台手机的米家 / 浏览器扫码")
                .font(.caption)
                .foregroundColor(.secondary)
                .multilineTextAlignment(.center)
            ZStack {
                RoundedRectangle(cornerRadius: 12)
                    .fill(Color.white)
                    .frame(width: 200, height: 200)
                if store.qrLoginLoading {
                    ProgressView().tint(.blue)
                } else if let img = store.qrImage {
                    Image(uiImage: img)
                        .interpolation(.none)
                        .resizable()
                        .scaledToFit()
                        .frame(width: 180, height: 180)
                } else {
                    Image(systemName: "qrcode")
                        .font(.system(size: 48))
                        .foregroundColor(.gray)
                }
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 6)
    }

    @ViewBuilder
    private var manualTab: some View {
        TextField("小米 User ID", text: $uid)
            .keyboardType(.numberPad)
        SecureField("passToken (V1:...)", text: $token)
            .autocorrectionDisabled()
            .textInputAutocapitalization(.never)
        Button("保存并加载") {
            onSubmitManual()
        }
        .frame(maxWidth: .infinity)
    }

    @ViewBuilder
    private var statusFooter: some View {
        if !store.qrErrorText.isEmpty {
            Text(store.qrErrorText)
                .font(.caption)
                .foregroundColor(.red)
        } else if !store.qrStatusText.isEmpty && !store.qrLoginLoading {
            Text(store.qrStatusText)
                .font(.caption)
                .foregroundColor(.secondary)
        }
        Button {
            store.startXiaomiOfficialLogin()
        } label: {
            Label("刷新登录会话 / 二维码", systemImage: "arrow.clockwise")
                .font(.caption)
                .frame(maxWidth: .infinity)
        }
    }
}

struct IOSLoginSheet: View {
    @ObservedObject var store: IOSAppStore
    @State private var loginTab = 0 // 0 = Official Web, 1 = QR Code, 2 = Manual Token
    @State private var uid = ""
    @State private var token = ""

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
                IOSXiaomiAuthSection(
                    store: store,
                    loginTab: $loginTab,
                    uid: $uid,
                    token: $token,
                    onSubmitManual: {
                        Task { await store.saveTokenAccount(uid: uid, passToken: token) }
                    }
                )
                Section("播放与省电") {
                    Toggle(isOn: Binding(
                        get: { store.smartQuality },
                        set: { store.setSmartQuality($0) }
                    )) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("智能省流降温（推荐）")
                            Text("全屏与主屏保持超清，四宫格与小窗自动流畅清晰度，静音时停传音频，显著降低发烫与耗电")
                                .font(.caption2)
                                .foregroundColor(.secondary)
                        }
                    }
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
                    Section("已保存账号") {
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
                            Button("刷新设备列表") {
                                Task {
                                    await store.loadCameras()
                                    store.showLoginSheet = false
                                }
                            }
                        }
                    }
                }
                Section("关于") {
                    HStack {
                        Text("版本")
                        Spacer()
                        Text("CamDeck v\(Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.4.4")")
                            .foregroundColor(.secondary)
                            .font(.system(.subheadline, design: .monospaced))
                    }
                }
            }
            .navigationTitle("账号设置")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { store.showLoginSheet = false }
                }
            }
            .onAppear {
                if store.qrLoginURL == nil && !store.qrLoginLoading {
                    store.startXiaomiOfficialLogin()
                }
            }
            .onDisappear {
                store.cancelXiaomiOfficialLogin()
            }
            .sheet(isPresented: $store.showXiaomiWebAuth) {
                if let url = store.qrLoginURL {
                    IOSSafariAuthSheet(url: url)
                        .ignoresSafeArea()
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
        .onChange(of: tab) { newTab in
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
                                title: "SD 卡回看",
                                stageText: "正在加载录像…",
                                isError: false,
                                isCompact: false
                            )
                        }
                    } else {
                        VStack(spacing: 8) {
                            Image(systemName: "sdcard")
                                .font(.system(size: 26, weight: .light))
                                .foregroundColor(.white.opacity(0.45))
                            Text(store.sdError.isEmpty ? "点选下方时间轴开始回看" : store.sdError)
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
                                .background(Color.black.opacity(0.72), in: Capsule())
                                .overlay(Capsule().strokeBorder(Color.white.opacity(0.16), lineWidth: 0.6))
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
                                .background(Color.black.opacity(0.72), in: Capsule())
                                .overlay(Capsule().strokeBorder(Color.white.opacity(0.16), lineWidth: 0.6))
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
                .onChange(of: store.sdSelectedDay) { _ in
                    viewCenterTS = 0
                    if let nb = store.sdSelectedDayBounds() {
                        ensureInitialCenter(bounds: nb, segs: store.sdSegmentsForSelectedDay())
                    }
                }
                .onChange(of: store.sdCurrentTS) { newTS in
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
                    Text("暂无本地录像").foregroundColor(.secondary)
                    Text("点击画面上的录像按钮即可保存视频")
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

// MARK: - Always-Ready Inline Bottom SD Playback Bar (Zero-Popup Scrubbing)

struct IOSInlinePlaybackBar: View {
    @ObservedObject var store: IOSAppStore
    let isFloating: Bool

    @State private var zoomIndex: Int = 3 // default 1小时 (index into zoomPresets)
    @State private var viewCenterTS: Double = 0
    @State private var dragStartCenter: Double? = nil
    @State private var scrubTS: Int? = nil

    private static let zoomPresets: [(span: Double, label: String, major: Int, minor: Int, showSeconds: Bool)] = [
        (120, "2分", 30, 5, true),
        (300, "5分", 60, 10, false),
        (900, "15分", 300, 60, false),
        (3600, "1小时", 600, 120, false),
        (14400, "4小时", 3600, 600, false),
        (86400, "24小时", 14400, 3600, false),
    ]

    private static let timeHMSFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss"
        return f
    }()

    private static let timeHMFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm"
        return f
    }()

    private var focusID: String { store.inlineFocusCameraID }
    private var isInSD: Bool { store.inlineSDPlaying[focusID] == true }
    private var isPaused: Bool { store.isPaused(focusID) }
    private var speed: Int { store.inlineSDSpeed[focusID] ?? 1 }
    private var activeTS: Int { store.inlineSDCurrentTS[focusID] ?? 0 }

    private func currentZoom() -> (span: Double, label: String, major: Int, minor: Int, showSeconds: Bool) {
        Self.zoomPresets[min(max(0, zoomIndex), Self.zoomPresets.count - 1)]
    }

    private func formatHMS(_ ts: Int) -> String {
        Self.timeHMSFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(ts)))
    }

    private func formatTick(_ ts: Int, showSeconds: Bool) -> String {
        let d = Date(timeIntervalSince1970: TimeInterval(ts))
        return showSeconds ? Self.timeHMSFormatter.string(from: d) : Self.timeHMFormatter.string(from: d)
    }

    private func shortDay(_ day: String) -> String {
        let parts = day.split(separator: "-")
        if parts.count == 3 { return "\(parts[1])/\(parts[2])" }
        return day
    }

    private func snapToRecorded(_ rawTS: Int, in segs: [SDTimelineSegment]) -> Int? {
        guard !segs.isEmpty else { return nil }
        var best: SDTimelineSegment? = nil
        var bestDist = Int.max
        for seg in segs {
            if rawTS >= seg.start && rawTS <= seg.end {
                return max(seg.start, min(seg.end > seg.start + 1 ? seg.end - 1 : seg.start, rawTS))
            }
            let d = min(abs(rawTS - seg.start), abs(rawTS - seg.end))
            if d < bestDist {
                bestDist = d
                best = seg
            }
        }
        if let b = best, bestDist <= 900 {
            return rawTS >= b.end ? max(b.start, b.end - 2) : b.start
        }
        return nil
    }

    var body: some View {
        let bounds = store.inlineSDSelectedDayBounds()
        let daySegs = store.inlineSDSegmentsForSelectedDay()
        let zp = currentZoom()

        VStack(spacing: 4) {
            // Row 1: Date pills + 实时 + Clock/Speed + Zoom + Local clips
            HStack(spacing: 5) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        ForEach(store.inlineSDDays.prefix(5).reversed(), id: \.self) { day in
                            let selected = (day == store.inlineSDSelectedDay)
                            Button {
                                store.inlineSDSelectedDay = day
                                if let b = store.inlineSDSelectedDayBounds() {
                                    let segs = store.inlineSDSegmentsForSelectedDay()
                                    viewCenterTS = Double(segs.last?.end ?? (b.start + 43200))
                                }
                            } label: {
                                Text(shortDay(day))
                                    .font(.system(size: 10.5, weight: selected ? .bold : .medium, design: .monospaced))
                                    .foregroundColor(selected ? .white : .white.opacity(0.60))
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 3)
                                    .background(selected ? Color.white.opacity(0.18) : Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 5))
                            }
                            .buttonStyle(.plain)
                        }

                        Button {
                            guard !focusID.isEmpty else { return }
                            Task { await store.returnInlineToLive(focusID) }
                        } label: {
                            Text("实时")
                                .font(.system(size: 10.5, weight: .bold))
                                .foregroundColor(!isInSD ? .white : .white.opacity(0.75))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background(
                                    !isInSD ? Color(red: 0.91, green: 0.42, blue: 0.14) : Color.white.opacity(0.10),
                                    in: RoundedRectangle(cornerRadius: 5)
                                )
                        }
                        .buttonStyle(.plain)
                    }
                }
                .frame(height: 22)

                if let st = scrubTS {
                    Text(formatHMS(st))
                        .font(.system(size: 10.5, weight: .bold, design: .monospaced))
                        .foregroundColor(.white)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2.5)
                        .background(Color(red: 0.91, green: 0.42, blue: 0.14), in: RoundedRectangle(cornerRadius: 4))
                } else if isInSD && activeTS > 1_000_000_000 {
                    Text(formatHMS(activeTS))
                        .font(.system(size: 10.5, weight: .bold, design: .monospaced))
                        .foregroundColor(.white)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2.5)
                        .background(Color(red: 0.91, green: 0.42, blue: 0.14).opacity(0.88), in: RoundedRectangle(cornerRadius: 4))
                }

                Button {
                    guard !focusID.isEmpty else { return }
                    Task { await store.cycleInlineSDSpeed(for: focusID) }
                } label: {
                    Text("\(speed)×")
                        .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                        .foregroundColor(speed > 1 ? Color(red: 0.98, green: 0.72, blue: 0.28) : .white.opacity(0.85))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 3)
                        .background(Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 5))
                }
                .buttonStyle(.plain)

                HStack(spacing: 2) {
                    Button {
                        if zoomIndex < Self.zoomPresets.count - 1 { zoomIndex += 1 }
                    } label: {
                        Image(systemName: "minus")
                            .font(.system(size: 10, weight: .bold))
                            .foregroundColor(.white.opacity(zoomIndex < Self.zoomPresets.count - 1 ? 0.85 : 0.3))
                            .frame(width: 20, height: 20)
                    }
                    .buttonStyle(.plain)
                    .disabled(zoomIndex >= Self.zoomPresets.count - 1)

                    Button {
                        if zoomIndex > 0 { zoomIndex -= 1 }
                    } label: {
                        Image(systemName: "plus")
                            .font(.system(size: 10, weight: .bold))
                            .foregroundColor(.white.opacity(zoomIndex > 0 ? 0.85 : 0.3))
                            .frame(width: 20, height: 20)
                    }
                    .buttonStyle(.plain)
                    .disabled(zoomIndex <= 0)
                }
                .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 5))

                Button {
                    store.refreshLocalClips()
                    store.showPlaybackSheet = true
                } label: {
                    Image(systemName: "film.stack")
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundColor(.white.opacity(0.82))
                        .frame(width: 24, height: 20)
                        .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 5))
                }
                .buttonStyle(.plain)
            }

            // Row 2: [Pause/Play Circle] [PTZ Joystick Circle] [ ========= Touch-Scrubbable Ruler ========= ]
            HStack(spacing: 6) {
                Button {
                    guard !focusID.isEmpty else { return }
                    store.toggleStreamPause(focusID)
                } label: {
                    Image(systemName: isPaused ? "play.fill" : "pause.fill")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundColor(.black)
                        .frame(width: 32, height: 32)
                        .background(Color.white.opacity(0.94), in: Circle())
                }
                .buttonStyle(.plain)

                Button {
                    withAnimation(.easeOut(duration: 0.16)) {
                        store.togglePTZJoystick()
                    }
                } label: {
                    Image(systemName: "circle.grid.cross.fill")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundColor(.white)
                        .frame(width: 32, height: 32)
                        .background(
                            store.showPTZJoystick
                                ? Color(red: 0.36, green: 0.56, blue: 1.0)
                                : Color.white.opacity(0.12),
                            in: Circle()
                        )
                        .overlay(
                            Circle().strokeBorder(
                                store.showPTZJoystick ? Color(red: 0.50, green: 0.68, blue: 1.0) : Color.white.opacity(0.18),
                                lineWidth: 0.8
                            )
                        )
                }
                .buttonStyle(.plain)

                if let bounds {
                    let defaultCenter: Double = {
                        if isInSD && activeTS >= bounds.start && activeTS <= bounds.end {
                            return Double(activeTS)
                        }
                        if let lastEnd = daySegs.last?.end {
                            return Double(lastEnd)
                        }
                        return Double(bounds.start + 43200)
                    }()
                    let centerVal = (viewCenterTS >= Double(bounds.start) && viewCenterTS <= Double(bounds.end)) ? viewCenterTS : defaultCenter
                    let halfSpan = zp.span / 2.0
                    let viewStart = centerVal - halfSpan
                    let viewEnd = centerVal + halfSpan

                    GeometryReader { geo in
                        let w = max(1.0, geo.size.width)
                        ZStack {
                            RoundedRectangle(cornerRadius: 6)
                                .fill(Color.white.opacity(0.07))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 6)
                                        .stroke(Color.white.opacity(0.12), lineWidth: 0.8)
                                )

                            Canvas { ctx, size in
                                let rulerH: CGFloat = 14
                                let barH = max(12, size.height - rulerH - 4)
                                let span = max(1.0, viewEnd - viewStart)

                                for seg in daySegs {
                                    let s = Double(seg.start)
                                    let e = Double(seg.end)
                                    if e < viewStart || s > viewEnd { continue }
                                    let x0 = (max(s, viewStart) - viewStart) / span * size.width
                                    let x1 = (min(e, viewEnd) - viewStart) / span * size.width
                                    let rect = CGRect(x: x0, y: 2, width: max(1.5, x1 - x0), height: barH)
                                    let color: Color = seg.type == 2
                                        ? Color(red: 0.85, green: 0.47, blue: 0.34)
                                        : (seg.type == 1 ? Color(red: 0.41, green: 0.60, blue: 1.0) : Color(red: 0.28, green: 0.32, blue: 0.40))
                                    ctx.fill(Path(rect), with: .color(color.opacity(0.94)))
                                }

                                let divY = 2 + barH + 1
                                var divPath = Path()
                                divPath.move(to: CGPoint(x: 0, y: divY))
                                divPath.addLine(to: CGPoint(x: size.width, y: divY))
                                ctx.stroke(divPath, with: .color(Color.white.opacity(0.12)), lineWidth: 0.7)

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
                                            tick.addLine(to: CGPoint(x: x, y: divY + 5))
                                            ctx.stroke(tick, with: .color(Color.white.opacity(0.45)), lineWidth: 0.9)
                                            let lbl = offset >= 86400 ? "24:00" : formatTick(ts, showSeconds: zp.showSeconds)
                                            let txt = Text(lbl)
                                                .font(.system(size: 8, weight: .medium, design: .monospaced))
                                                .foregroundColor(Color.white.opacity(0.65))
                                            ctx.draw(txt, at: CGPoint(x: min(max(18, x), size.width - 18), y: divY + 8.5), anchor: .center)
                                        } else {
                                            tick.move(to: CGPoint(x: x, y: divY))
                                            tick.addLine(to: CGPoint(x: x, y: divY + 3))
                                            ctx.stroke(tick, with: .color(Color.white.opacity(0.22)), lineWidth: 0.6)
                                        }
                                    }
                                    offset += zp.minor
                                }
                            }
                            .clipShape(RoundedRectangle(cornerRadius: 6))

                            // Center playhead needle
                            VStack(spacing: 0) {
                                Image(systemName: "arrowtriangle.down.fill")
                                    .font(.system(size: 6))
                                    .foregroundColor(Color.white.opacity(0.95))
                                Rectangle()
                                    .fill(Color.white.opacity(0.95))
                                    .frame(width: 1.8)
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
                                    let dt = -(Double(val.translation.width) / Double(w)) * zp.span
                                    let clamped = min(max(Double(bounds.start), base + dt), Double(bounds.end - 1))
                                    viewCenterTS = clamped
                                    scrubTS = Int(clamped)
                                }
                                .onEnded { val in
                                    let base = dragStartCenter ?? centerVal
                                    dragStartCenter = nil
                                    let rawTarget: Int
                                    if abs(val.translation.width) < 4 {
                                        // Direct tap on bar jumps right to tapped timestamp
                                        let frac = max(0.0, min(1.0, Double(val.location.x) / Double(w)))
                                        let tapped = viewStart + frac * zp.span
                                        rawTarget = Int(min(max(Double(bounds.start), tapped), Double(bounds.end - 1)))
                                    } else {
                                        let dt = -(Double(val.translation.width) / Double(w)) * zp.span
                                        rawTarget = Int(min(max(Double(bounds.start), base + dt), Double(bounds.end - 1)))
                                    }
                                    scrubTS = nil
                                    guard !focusID.isEmpty else { return }
                                    if let snapped = snapToRecorded(rawTarget, in: daySegs) {
                                        viewCenterTS = Double(snapped)
                                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                        Task { await store.seekInlineSD(sid: focusID, to: snapped) }
                                    }
                                }
                        )
                    }
                    .frame(height: 40)
                } else {
                    ZStack {
                        RoundedRectangle(cornerRadius: 6)
                            .fill(Color.white.opacity(0.06))
                        if store.inlineSDLoading {
                            HStack(spacing: 6) {
                                ProgressView().scaleEffect(0.7).tint(.white)
                                Text("加载时间轴…")
                                    .font(.system(size: 11))
                                    .foregroundColor(.white.opacity(0.6))
                            }
                        } else {
                            Button {
                                guard !focusID.isEmpty else { return }
                                Task { await store.ensureInlineSDTimeline(for: focusID, forceRefresh: true) }
                            } label: {
                                Text(store.inlineSDError.isEmpty ? "点按加载录像时间轴" : store.inlineSDError)
                                    .font(.system(size: 11))
                                    .foregroundColor(.white.opacity(0.55))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .frame(height: 40)
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(isFloating ? Color.black.opacity(0.78) : Color(red: 0.04, green: 0.045, blue: 0.055))
        .overlay(alignment: .top) {
            Rectangle().fill(Color.white.opacity(0.10)).frame(height: 0.6)
        }
        .onAppear {
            if !focusID.isEmpty && store.inlineSDCameraID != focusID {
                Task { await store.ensureInlineSDTimeline(for: focusID) }
            } else if let b = store.inlineSDSelectedDayBounds(), viewCenterTS < Double(b.start) || viewCenterTS > Double(b.end) {
                let segs = store.inlineSDSegmentsForSelectedDay()
                viewCenterTS = Double(segs.last?.end ?? (b.start + 43200))
            }
        }
        .onChange(of: focusID) { newID in
            if !newID.isEmpty {
                viewCenterTS = 0
                Task { await store.ensureInlineSDTimeline(for: newID) }
            }
        }
        .onChange(of: activeTS) { newTS in
            if isInSD && scrubTS == nil && newTS > 1_000_000_000 {
                viewCenterTS = Double(newTS)
            }
        }
    }
}

// MARK: - Floating Touch PTZ Joystick

struct IOSPTZJoystickOverlay: View {
    @ObservedObject var store: IOSAppStore
    @State private var knobOffset: CGSize = .zero
    @State private var activeDirection: String = ""
    @State private var activeStreamID: String = ""

    private let padSize: CGFloat = 122
    private let knobSize: CGFloat = 38
    private let maxRadius: CGFloat = 24
    private let deadzone: CGFloat = 10

    private var focusID: String { store.inlineFocusCameraID }

    private var camName: String {
        store.cameras.first(where: { $0.id == focusID })?.name ?? "云台摇杆"
    }

    private var statusHint: String {
        switch activeDirection {
        case "left": return "← 向左"
        case "right": return "→ 向右"
        case "up": return "↑ 向上"
        case "down": return "↓ 向下"
        default: return "按住拖动 · 松手即停"
        }
    }

    private func computeDirection(dx: CGFloat, dy: CGFloat) -> (dir: String, offset: CGSize) {
        let dist = hypot(dx, dy)
        let clamped: CGSize
        if dist > maxRadius, dist > 0 {
            let scale = maxRadius / dist
            clamped = CGSize(width: dx * scale, height: dy * scale)
        } else {
            clamped = CGSize(width: dx, height: dy)
        }
        if dist < deadzone {
            return ("", clamped)
        }
        if abs(dx) >= abs(dy) {
            return (dx > 0 ? "right" : "left", clamped)
        }
        return (dy > 0 ? "down" : "up", clamped)
    }

    private func updateDirection(_ newDir: String) {
        guard newDir != activeDirection else { return }
        let prev = activeDirection
        activeDirection = newDir
        if !newDir.isEmpty {
            activeStreamID = focusID
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            store.sendPTZ(activeStreamID, direction: newDir)
        } else if !prev.isEmpty {
            let stopID = activeStreamID.isEmpty ? focusID : activeStreamID
            activeStreamID = ""
            store.sendPTZ(stopID, direction: "stop")
        }
    }

    private func resetToCenter(sendStop: Bool) {
        let wasActive = !activeDirection.isEmpty
        let stopID = activeStreamID.isEmpty ? focusID : activeStreamID
        activeDirection = ""
        activeStreamID = ""
        withAnimation(.spring(response: 0.22, dampingFraction: 0.72)) {
            knobOffset = .zero
        }
        if sendStop && wasActive && !stopID.isEmpty {
            store.sendPTZ(stopID, direction: "stop")
        }
    }

    var body: some View {
        let accent = Color(red: 0.41, green: 0.60, blue: 1.0)
        VStack(spacing: 6) {
            HStack(spacing: 4) {
                Text(camName)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundColor(.white.opacity(0.92))
                    .lineLimit(1)
                Spacer(minLength: 4)
                Button {
                    resetToCenter(sendStop: true)
                    withAnimation(.easeOut(duration: 0.16)) {
                        store.showPTZJoystick = false
                    }
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundColor(.white.opacity(0.65))
                        .frame(width: 22, height: 22)
                        .background(Color.white.opacity(0.08), in: Circle())
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 4)

            ZStack {
                Circle()
                    .fill(Color(red: 0.11, green: 0.12, blue: 0.14).opacity(0.92))
                    .overlay(Circle().strokeBorder(Color.white.opacity(0.14), lineWidth: 1))

                Circle()
                    .fill(Color.black.opacity(0.45))
                    .frame(width: padSize - 38, height: padSize - 38)

                // Directional chevrons
                Image(systemName: "chevron.up")
                    .font(.system(size: 10, weight: .bold))
                    .foregroundColor(activeDirection == "up" ? accent : .white.opacity(0.42))
                    .offset(y: -(padSize / 2 - 12))
                Image(systemName: "chevron.down")
                    .font(.system(size: 10, weight: .bold))
                    .foregroundColor(activeDirection == "down" ? accent : .white.opacity(0.42))
                    .offset(y: padSize / 2 - 12)
                Image(systemName: "chevron.left")
                    .font(.system(size: 10, weight: .bold))
                    .foregroundColor(activeDirection == "left" ? accent : .white.opacity(0.42))
                    .offset(x: -(padSize / 2 - 12))
                Image(systemName: "chevron.right")
                    .font(.system(size: 10, weight: .bold))
                    .foregroundColor(activeDirection == "right" ? accent : .white.opacity(0.42))
                    .offset(x: padSize / 2 - 12)

                // Tactile thumb knob
                Circle()
                    .fill(Color(red: 0.95, green: 0.96, blue: 0.97))
                    .frame(width: knobSize, height: knobSize)
                    .overlay(
                        Circle().strokeBorder(activeDirection.isEmpty ? Color.white.opacity(0.35) : accent, lineWidth: activeDirection.isEmpty ? 1 : 2)
                    )
                    .overlay(
                        Circle()
                            .fill(activeDirection.isEmpty ? Color.black.opacity(0.32) : accent)
                            .frame(width: 6, height: 6)
                    )
                    .shadow(color: .black.opacity(0.35), radius: 4, y: 2)
                    .offset(knobOffset)
            }
            .frame(width: padSize, height: padSize)
            .contentShape(Circle())
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { val in
                        let cx = padSize / 2
                        let cy = padSize / 2
                        let res = computeDirection(dx: val.location.x - cx, dy: val.location.y - cy)
                        knobOffset = res.offset
                        updateDirection(res.dir)
                    }
                    .onEnded { _ in
                        resetToCenter(sendStop: true)
                    }
            )

            Text(statusHint)
                .font(.system(size: 10, weight: .medium))
                .foregroundColor(activeDirection.isEmpty ? .white.opacity(0.55) : accent)
                .lineLimit(1)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .frame(width: 154)
        .background(Color(red: 0.09, green: 0.10, blue: 0.12).opacity(0.92), in: RoundedRectangle(cornerRadius: 16))
        .overlay(
            RoundedRectangle(cornerRadius: 16)
                .strokeBorder(Color.white.opacity(0.18), lineWidth: 0.8)
        )
        .onChange(of: focusID) { _ in
            resetToCenter(sendStop: true)
        }
        .onDisappear {
            resetToCenter(sendStop: true)
        }
    }
}

// MARK: - Cloud Event Video Viewer (Doorbell & Event Clips)

struct IOSCloudEventsSheet: View {
    @ObservedObject var store: IOSAppStore
    @Environment(\.dismiss) private var dismiss

    @State private var selectedDay: String = ""
    @State private var activeEvent: CloudEventItem? = nil
    @State private var player: AVPlayer? = nil
    @State private var currentAsset: AVAsset? = nil
    @State private var currentSingleFile: URL? = nil
    @State private var tempFiles: [URL] = []
    @State private var loadingClip: Bool = false
    @State private var clipError: String = ""
    @State private var isMuted: Bool = true
    @State private var savingToPhotos: Bool = false
    @State private var loadTask: Task<Void, Never>? = nil

    private var filteredEvents: [CloudEventItem] {
        if selectedDay.isEmpty { return store.cloudEvents }
        return store.cloudEvents.filter { $0.day == selectedDay }
    }

    var body: some View {
        NavigationView {
            VStack(spacing: 0) {
                playerStage
                if let ev = activeEvent {
                    activeEventBar(ev)
                }
                if !store.cloudEventDays.isEmpty {
                    dayFilterStrip
                }
                eventListBody
            }
            .background(Color(red: 0.04, green: 0.045, blue: 0.055))
            .navigationTitle(store.cloudEventsCamera?.name ?? "门铃录像")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .navigationBarLeading) {
                    Button {
                        if let cam = store.cloudEventsCamera {
                            Task { await store.fetchCloudEvents(for: cam) }
                        }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 14, weight: .medium))
                    }
                    .disabled(store.cloudEventsLoading)
                }
                ToolbarItem(placement: .navigationBarTrailing) {
                    Button("完成") {
                        dismiss()
                    }
                }
            }
        }
        .preferredColorScheme(.dark)
        .onChange(of: store.cloudEvents) { events in
            if let first = events.first,
               (activeEvent == nil || !events.contains(where: { $0.fileID == activeEvent?.fileID })) {
                selectAndPlay(first)
            }
        }
        .onAppear {
            if let first = store.cloudEvents.first, activeEvent == nil {
                selectAndPlay(first)
            }
        }
        .onDisappear {
            cleanupPlayback()
        }
    }

    private var playerStage: some View {
        ZStack {
            Color.black
            if let player {
                VideoPlayer(player: player)
            } else if let ev = activeEvent, !ev.imgURL.isEmpty, let url = URL(string: ev.imgURL) {
                AsyncImage(url: url) { phase in
                    if case .success(let img) = phase {
                        img.resizable().aspectRatio(contentMode: .fit)
                    } else {
                        Color.black
                    }
                }
            } else {
                VStack(spacing: 8) {
                    Image(systemName: "bell.badge.fill")
                        .font(.system(size: 28))
                        .foregroundColor(Color(red: 0.96, green: 0.65, blue: 0.14).opacity(0.8))
                    Text(store.cloudEventsLoading ? "正在加载录像列表…" : "选择下方录像开始播放")
                        .font(.system(size: 12.5))
                        .foregroundColor(.white.opacity(0.6))
                }
            }

            if loadingClip {
                ZStack {
                    Color.black.opacity(0.55)
                    VStack(spacing: 8) {
                        ProgressView()
                            .tint(.white)
                        Text("正在加载录像…")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundColor(.white.opacity(0.85))
                    }
                }
            } else if !clipError.isEmpty {
                ZStack {
                    Color.black.opacity(0.68)
                    VStack(spacing: 8) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .foregroundColor(.orange)
                        Text(clipError)
                            .font(.system(size: 12))
                            .foregroundColor(.white.opacity(0.85))
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 16)
                        if let ev = activeEvent {
                            Button("重试") {
                                selectAndPlay(ev)
                            }
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundColor(.white)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 6)
                            .background(Color.white.opacity(0.18), in: Capsule())
                        }
                    }
                }
            }
        }
        .aspectRatio(16 / 9, contentMode: .fit)
        .frame(maxWidth: .infinity)
    }

    private func activeEventBar(_ ev: CloudEventItem) -> some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(ev.label)
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundColor(.white)
                    .lineLimit(1)
                Text("\(shortDay(ev.day)) \(ev.timeStr) · \(formatDur(ev.duration))")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundColor(.white.opacity(0.58))
            }
            Spacer()
            Button {
                isMuted.toggle()
                player?.isMuted = isMuted
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: isMuted ? "speaker.slash.fill" : "speaker.wave.2.fill")
                        .font(.system(size: 11.5, weight: .semibold))
                    Text(isMuted ? "静音" : "有声")
                        .font(.system(size: 11.5, weight: .medium))
                }
                .foregroundColor(isMuted ? .white.opacity(0.75) : Color(red: 0.22, green: 0.85, blue: 0.56))
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(Color.white.opacity(0.10), in: Capsule())
            }
            .buttonStyle(.plain)

            Button {
                exportCurrentClipToPhotos()
            } label: {
                HStack(spacing: 4) {
                    if savingToPhotos {
                        ProgressView().scaleEffect(0.7).tint(.white)
                    } else {
                        Image(systemName: "square.and.arrow.down")
                            .font(.system(size: 11.5, weight: .semibold))
                    }
                    Text("保存")
                        .font(.system(size: 11.5, weight: .medium))
                }
                .foregroundColor(.white)
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(Color.white.opacity(0.12), in: Capsule())
            }
            .buttonStyle(.plain)
            .disabled(savingToPhotos || loadingClip || (currentAsset == nil && currentSingleFile == nil))
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(Color(red: 0.08, green: 0.088, blue: 0.105))
    }

    private var dayFilterStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                dayPill(title: "全部 (\(store.cloudEvents.count))", day: "")
                ForEach(store.cloudEventDays, id: \.self) { day in
                    dayPill(title: shortDay(day), day: day)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 9)
        }
        .background(Color(red: 0.055, green: 0.06, blue: 0.072))
    }

    private func dayPill(title: String, day: String) -> some View {
        let active = selectedDay == day
        return Button {
            selectedDay = day
        } label: {
            Text(title)
                .font(.system(size: 11.5, weight: active ? .semibold : .regular))
                .foregroundColor(active ? .black : .white.opacity(0.75))
                .padding(.horizontal, 11)
                .padding(.vertical, 5)
                .background(active ? Color.white : Color.white.opacity(0.09), in: Capsule())
        }
        .buttonStyle(.plain)
    }

    private var eventListBody: some View {
        Group {
            if store.cloudEventsLoading && store.cloudEvents.isEmpty {
                VStack(spacing: 10) {
                    Spacer()
                    ProgressView().tint(.white)
                    Text("正在拉取门铃录制记录…")
                        .font(.system(size: 12.5))
                        .foregroundColor(.white.opacity(0.6))
                    Spacer()
                }
            } else if filteredEvents.isEmpty {
                VStack(spacing: 10) {
                    Spacer()
                    Image(systemName: "film.stack")
                        .font(.system(size: 26))
                        .foregroundColor(.white.opacity(0.35))
                    Text(store.cloudEventsError.isEmpty ? "当天暂无录像" : store.cloudEventsError)
                        .font(.system(size: 13))
                        .foregroundColor(.white.opacity(0.55))
                    Spacer()
                }
            } else {
                ScrollView {
                    LazyVStack(spacing: 8) {
                        ForEach(filteredEvents) { ev in
                            eventRow(ev)
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                }
            }
        }
    }

    private func eventRow(_ ev: CloudEventItem) -> some View {
        let isSelected = activeEvent?.fileID == ev.fileID
        return Button {
            selectAndPlay(ev)
        } label: {
            HStack(spacing: 11) {
                ZStack(alignment: .bottomTrailing) {
                    if !ev.imgURL.isEmpty, let url = URL(string: ev.imgURL) {
                        AsyncImage(url: url) { phase in
                            switch phase {
                            case .success(let img):
                                img.resizable().aspectRatio(contentMode: .fill)
                            default:
                                Color.white.opacity(0.08)
                            }
                        }
                    } else {
                        Color.white.opacity(0.08)
                    }
                    Text(formatDur(ev.duration))
                        .font(.system(size: 9.5, weight: .semibold, design: .monospaced))
                        .foregroundColor(.white)
                        .padding(.horizontal, 5)
                        .padding(.vertical, 2)
                        .background(Color.black.opacity(0.75), in: RoundedRectangle(cornerRadius: 4))
                        .padding(4)
                }
                .frame(width: 104, height: 60)
                .clipShape(RoundedRectangle(cornerRadius: 8))

                VStack(alignment: .leading, spacing: 5) {
                    HStack(spacing: 6) {
                        Text(ev.label)
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundColor(.white)
                            .lineLimit(1)
                        if isSelected {
                            Text("播放中")
                                .font(.system(size: 9.5, weight: .bold))
                                .foregroundColor(.black)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1.5)
                                .background(Color(red: 0.22, green: 0.85, blue: 0.56), in: Capsule())
                        }
                    }
                    Text("\(shortDay(ev.day))  \(ev.timeStr)")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundColor(.white.opacity(0.55))
                }
                Spacer()
                Image(systemName: isSelected ? "play.circle.fill" : "play.circle")
                    .font(.system(size: 20))
                    .foregroundColor(isSelected ? Color(red: 0.22, green: 0.85, blue: 0.56) : .white.opacity(0.35))
            }
            .padding(8)
            .background(
                isSelected ? Color.white.opacity(0.11) : Color.white.opacity(0.045),
                in: RoundedRectangle(cornerRadius: 11)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 11)
                    .strokeBorder(isSelected ? Color(red: 0.22, green: 0.85, blue: 0.56).opacity(0.55) : Color.white.opacity(0.06), lineWidth: 0.9)
            )
        }
        .buttonStyle(.plain)
    }

    private func selectAndPlay(_ ev: CloudEventItem) {
        loadTask?.cancel()
        activeEvent = ev
        clipError = ""
        loadingClip = true
        player?.pause()

        loadTask = Task {
            do {
                try? AVAudioSession.sharedInstance().setCategory(.playback, mode: .moviePlayback, options: [.mixWithOthers])
                try? AVAudioSession.sharedInstance().setActive(true)

                let segURLs = try await store.fetchCloudEventSegmentURLs(clipURL: ev.clipURL)
                try Task.checkCancellation()

                // Download decrypted hvc1 MP4 segments from local go2rtc in parallel to temp files so
                // AVMutableComposition stitches multi-segment clips rapidly with unified scrubbing & Photo export.
                let tmpDir = FileManager.default.temporaryDirectory
                let prefix = "camdeck_ev_\(ev.fileID)_\(UUID().uuidString.prefix(6))"
                var indexedFiles = Array<URL?>(repeating: nil, count: segURLs.count)
                try await withThrowingTaskGroup(of: (Int, URL).self) { group in
                    for (idx, segURL) in segURLs.enumerated() {
                        group.addTask {
                            try Task.checkCancellation()
                            let (data, resp) = try await URLSession.shared.data(from: segURL)
                            guard (resp as? HTTPURLResponse)?.statusCode == 200, !data.isEmpty else {
                                throw NSError(domain: "CamDeck", code: -4, userInfo: [NSLocalizedDescriptionKey: "下载视频分段失败"])
                            }
                            let dst = tmpDir.appendingPathComponent("\(prefix)_\(idx).mp4")
                            try data.write(to: dst, options: .atomic)
                            return (idx, dst)
                        }
                    }
                    for try await (idx, dst) in group {
                        indexedFiles[idx] = dst
                    }
                }
                let localFiles = indexedFiles.compactMap { $0 }
                guard !localFiles.isEmpty else {
                    throw NSError(domain: "CamDeck", code: -5, userInfo: [NSLocalizedDescriptionKey: "录像内容为空"])
                }

                let (item, asset, singleFile) = try await buildPlayableItem(from: localFiles)
                try Task.checkCancellation()

                await MainActor.run {
                    let oldFiles = self.tempFiles
                    self.tempFiles = localFiles
                    self.currentAsset = asset
                    self.currentSingleFile = singleFile
                    if let existing = self.player {
                        existing.replaceCurrentItem(with: item)
                        existing.isMuted = self.isMuted
                        existing.play()
                    } else {
                        let p = AVPlayer(playerItem: item)
                        p.isMuted = self.isMuted
                        p.play()
                        self.player = p
                    }
                    for f in oldFiles {
                        try? FileManager.default.removeItem(at: f)
                    }
                    self.loadingClip = false
                }
            } catch is CancellationError {
                return
            } catch {
                await MainActor.run {
                    self.loadingClip = false
                    self.clipError = error.localizedDescription
                }
            }
        }
    }

    private func buildPlayableItem(from files: [URL]) async throws -> (AVPlayerItem, AVAsset, URL?) {
        if files.count == 1, let first = files.first {
            let asset = AVURLAsset(url: first)
            return (AVPlayerItem(asset: asset), asset, first)
        }
        let comp = AVMutableComposition()
        let compVideo = comp.addMutableTrack(withMediaType: .video, preferredTrackID: kCMPersistentTrackID_Invalid)
        let compAudio = comp.addMutableTrack(withMediaType: .audio, preferredTrackID: kCMPersistentTrackID_Invalid)
        var cursor = CMTime.zero
        for f in files {
            let asset = AVURLAsset(url: f)
            let dur = try await asset.load(.duration)
            guard dur.isValid && dur.seconds > 0.01 else { continue }
            let range = CMTimeRange(start: .zero, duration: dur)
            if let vTrack = try await asset.loadTracks(withMediaType: .video).first {
                try compVideo?.insertTimeRange(range, of: vTrack, at: cursor)
            }
            if let aTrack = try await asset.loadTracks(withMediaType: .audio).first {
                try? compAudio?.insertTimeRange(range, of: aTrack, at: cursor)
            }
            cursor = CMTimeAdd(cursor, dur)
        }
        return (AVPlayerItem(asset: comp), comp, nil)
    }

    private func exportCurrentClipToPhotos() {
        guard !savingToPhotos else { return }
        if let single = currentSingleFile {
            savingToPhotos = true
            Task {
                _ = await store.saveCloudVideoFileToPhotos(single)
                await MainActor.run { savingToPhotos = false }
            }
            return
        }
        guard let asset = currentAsset else { return }
        savingToPhotos = true
        Task {
            let outURL = FileManager.default.temporaryDirectory.appendingPathComponent("camdeck_export_\(UUID().uuidString.prefix(8)).mp4")
            try? FileManager.default.removeItem(at: outURL)
            if let exporter = AVAssetExportSession(asset: asset, presetName: AVAssetExportPresetPassthrough) {
                exporter.outputURL = outURL
                exporter.outputFileType = .mp4
                await exporter.export()
                if exporter.status == .completed {
                    _ = await store.saveCloudVideoFileToPhotos(outURL)
                } else {
                    store.showToast("导出视频失败")
                }
            }
            try? FileManager.default.removeItem(at: outURL)
            await MainActor.run { savingToPhotos = false }
        }
    }

    private func clearTempFiles() {
        for f in tempFiles {
            try? FileManager.default.removeItem(at: f)
        }
        tempFiles.removeAll()
    }

    private func cleanupPlayback() {
        loadTask?.cancel()
        loadTask = nil
        player?.pause()
        player?.replaceCurrentItem(with: nil)
        player = nil
        currentAsset = nil
        currentSingleFile = nil
        clearTempFiles()
    }

    private func shortDay(_ day: String) -> String {
        let parts = day.split(separator: "-")
        if parts.count == 3 { return "\(parts[1])/\(parts[2])" }
        return day
    }

    private func formatDur(_ sec: Double) -> String {
        let s = max(1, Int(round(sec)))
        if s >= 60 { return String(format: "%d:%02d", s / 60, s % 60) }
        return "\(s)s"
    }
}
