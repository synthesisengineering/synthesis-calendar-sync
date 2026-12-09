// swift-tools-version: 5.9
import PackageDescription
let package = Package(name: "CalendarIndex", platforms: [.iOS(.v17), .macOS(.v13)],
    products: [.library(name: "CalendarIndex", targets: ["CalendarIndex"])],
    targets: [.target(name: "CalendarIndex", path: "Sources/CalendarIndex"),
              .testTarget(name: "CalendarIndexTests", dependencies: ["CalendarIndex"], path: "Tests/CalendarIndexTests")])
