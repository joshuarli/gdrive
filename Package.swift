// swift-tools-version: 6.4

import PackageDescription

let strict: [SwiftSetting] = [
    .swiftLanguageMode(.v6),
    .defaultIsolation(nil),
    .enableExperimentalFeature("StrictConcurrency"),
]

let package = Package(
    name: "GCSF",
    platforms: [
        .macOS(.v27),
    ],
    products: [
        .library(name: "GCSFCore", targets: ["GCSFCore"]),
        .library(name: "GCSFFUSE", targets: ["GCSFFUSE"]),
        .library(name: "GCSFLegacyFSKit", targets: ["GCSFLegacyFSKit"]),
        .executable(name: "gcsf", targets: ["gcsf-cli"]),
        .executable(name: "gcsf-fuse-fixture", targets: ["gcsf-fuse-fixture"]),
        .library(name: "GCSFTestSupport", targets: ["GCSFTestSupport"]),
    ],
    targets: [
        .systemLibrary(name: "CFuse3", pkgConfig: "fuse3"),
        .target(name: "CFuseBridge", dependencies: ["CFuse3"]),
        .target(name: "GCSFFUSE", dependencies: ["GCSFCore", "CFuseBridge", "CFuse3"], swiftSettings: strict),
        .target(
            name: "GCSFCore",
            swiftSettings: strict,
            linkerSettings: [
                .linkedLibrary("sqlite3"),
            ]
        ),
        .target(
            name: "GCSFLegacyFSKit",
            dependencies: ["GCSFCore"],
            swiftSettings: strict
        ),
        .executableTarget(
            name: "gcsf-cli",
            dependencies: ["GCSFCore", "GCSFFUSE"],
            exclude: ["gcsf-cli.entitlements"],
            swiftSettings: strict
        ),
        .executableTarget(
            name: "gcsf-fuse-fixture",
            dependencies: ["GCSFCore", "GCSFFUSE", "GCSFTestSupport"],
            path: "tests/fuse/server",
            swiftSettings: strict
        ),
        .target(
            name: "GCSFTestSupport",
            dependencies: ["GCSFCore"],
            swiftSettings: strict
        ),
        .testTarget(
            name: "GCSFCoreTests",
            dependencies: ["GCSFCore", "GCSFLegacyFSKit", "GCSFTestSupport", "GCSFFUSE"],
            swiftSettings: strict
        ),
    ],
    swiftLanguageModes: [.v6]
)
