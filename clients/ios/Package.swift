// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "MediaPairing",
    platforms: [.iOS(.v16)],
    products: [.library(name: "MediaPairing", targets: ["MediaPairing"])],
    targets: [
        .target(name: "MediaPairing"),
    ]
)
