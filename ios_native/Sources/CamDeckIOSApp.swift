import SwiftUI

@main
struct CamDeckIOSApp: App {
    @StateObject private var store = IOSAppStore()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            IOSContentView(store: store)
        }
        .onChange(of: scenePhase) { _, newPhase in
            store.handleScenePhase(newPhase)
        }
    }
}
