import ExtensionFoundation
import Foundation
import FSKit
import GCSFCore
import GCSFLegacyFSKit

@main
struct GCSFExtensionMain: UnaryFileSystemExtension {
    let fileSystem = GCSFFileSystem(makeEngine: { session in
        LiveSession.production(
            session: session,
            container: RuntimeBoundary.groupContainerURL(home: FileManager.default.homeDirectoryForCurrentUser),
            tokens: KeychainRefreshTokenStore()
        )
    })
}
