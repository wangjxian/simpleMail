// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "SimpleMailCore",
    platforms: [.macOS("26.0"), .iOS(.v18)],
    products: [.library(name: "SimpleMailCore", targets: ["SimpleMailCore"])],
    targets: [
        .binaryTarget(name: "SimpleMailCoreFFI", path: "SimpleMailCoreFFI.xcframework"),
        .target(
            name: "SimpleMailCore",
            dependencies: ["SimpleMailCoreFFI"],
            linkerSettings: [
                .linkedLibrary("sqlite3", .when(platforms: [.iOS])),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("CoreFoundation"),
            ]
        ),
    ],
    swiftLanguageModes: [.v6]
)
