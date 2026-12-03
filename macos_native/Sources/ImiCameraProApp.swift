import AppKit
import SwiftUI

final class AppDelegate: NSObject, NSApplicationDelegate {
    weak var store: AppStore?

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.appearance = NSAppearance(named: .darkAqua)
        NSApp.activate(ignoringOtherApps: true)
    }

    func applicationWillTerminate(_ notification: Notification) {
        Task { @MainActor in
            store?.shutdown()
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }
}

@main
struct CamDeckApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var appDelegate
    @StateObject private var store = AppStore()

    var body: some Scene {
        WindowGroup("CamDeck") {
            ContentView(store: store)
                .frame(minWidth: 760, minHeight: 460)
                .onAppear {
                    appDelegate.store = store
                }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1360, height: 820)
        .commands {
            CommandMenu("视图") {
                Button("切换侧栏") {
                    withAnimation(.easeOut(duration: 0.15)) { store.showSidebar.toggle() }
                }
                .keyboardShortcut("s", modifiers: [])

                Button("沉浸纯画面模式") {
                    withAnimation(.easeOut(duration: 0.15)) { store.immersiveMode.toggle() }
                }
                .keyboardShortcut("h", modifiers: [])

                Button("录像回看时间轴") {
                    store.refreshLocalClips()
                    withAnimation(.easeOut(duration: 0.15)) { store.showPlaybackDrawer.toggle() }
                }
                .keyboardShortcut("r", modifiers: [.command])

                Divider()

                Button("切换填充模式") {
                    store.cycleFitMode()
                }
                .keyboardShortcut("f", modifiers: [])
            }
        }
    }
}
