import AppKit
import Foundation
import FSKit
import GCSFCore

public extension GCSFCommandEnvironment {
    static func live(unmount: @escaping @Sendable (URL) throws -> Void) -> GCSFCommandEnvironment {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return GCSFCommandEnvironment(
            container: RuntimeBoundary.groupContainerURL(home: home),
            mountSingleVolume: { url, bundleID, options, completion in
                let resource = FSGenericURLResource(url: url)
                FSClient.shared.mountSingleVolume(
                    resource: resource,
                    bundleID: bundleID,
                    options: options,
                    completionHandler: completion
                )
            },
            unmount: unmount,
            openBrowser: { url in
                await MainActor.run {
                    _ = NSWorkspace.shared.open(url)
                }
            },
            tokenEndpoint: OAuthDrive.tokenEndpoint,
            tokens: KeychainRefreshTokenStore(),
            legacyConfigDirectory: home.appending(path: ".config/gcsf", directoryHint: .isDirectory)
        )
    }
}
