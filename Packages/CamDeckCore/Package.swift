// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "CamDeckCore",
    platforms: [
        .macOS(.v14),
        .iOS(.v17),
    ],
    products: [
        .library(name: "CamDeckCore", targets: ["CamDeckCore"]),
    ],
    targets: [
        .target(name: "CamDeckCore"),
    ]
)
