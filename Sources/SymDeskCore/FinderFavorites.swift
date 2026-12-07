import Foundation
#if os(macOS)
@preconcurrency import CoreServices

/// Helper to register or remove a folder in Finder's Favorites sidebar.
///
/// Uses the Launch Services shared file list API (`LSSharedFileList`) to add
/// the vault folder to the Finder sidebar so users can reach it directly
/// without navigating manually each time. The API is formally deprecated but
/// still functions; the deprecation warnings are suppressed only in this
/// file, and the sentinel constants `kLSSharedFileListItemBeforeFirst` /
/// `kLSSharedFileListItemLast` are never used directly — passing either into
/// `LSSharedFileListInsertItemURL` from Swift makes ARC retain the sentinel
/// pointer and crashes the process. Insertion always anchors on a real item
/// from the current snapshot instead.
public enum FinderFavorites {

    /// Resolution flags for `LSSharedFileListItemCopyResolvedURL`.
    ///
    /// Passing `0` here — as this file did — lets Launch Services *mount* a
    /// device in the sidebar and ask the user for it while resolving. On
    /// macOS that is exactly the removable-volume prompt, and every I/O on
    /// that device stalls until it is answered (issue #1409). Resolving must
    /// therefore never mount and never interact.
    private static let resolutionFlags = UInt32(
        kLSSharedFileListNoUserInteraction | kLSSharedFileListDoNotMountVolumes
    )

    /// The item's display name, which is the volume name for a device entry.
    /// Reading it does not touch the file system, unlike resolving the URL.
    /// An item without a name returns `nil`, which skips the cheap filter and
    /// falls back to resolving that one item.
    private static func displayName(of item: LSSharedFileListItem) -> String? {
        let name = LSSharedFileListItemCopyDisplayName(item).takeRetainedValue() as String
        return name.isEmpty ? nil : name
    }

    /// Returns the resolved `LSSharedFileListItem` matching `folderURL`, if any.
    ///
    /// Two guards keep this from touching an external device the user never
    /// configured (issue #1409):
    ///
    /// - An item is resolved only when its display name could be the wanted
    ///   folder, so the sidebar's other entries — including mounted volumes —
    ///   are never read through.
    /// - A resolved URL on `/Volumes` is accepted only when it is the wanted
    ///   folder itself, i.e. the user configured a vault there.
    private static func existingItem(
        in list: LSSharedFileList,
        matching folderURL: URL
    ) -> LSSharedFileListItem? {
        let path = folderURL.standardizedFileURL.path
        let wantedName = folderURL.lastPathComponent
        let deniedVolumes = RemovableVolumeDenials().volumes()
        var seed: UInt32 = 0
        guard let snapshot = LSSharedFileListCopySnapshot(list, &seed)?.takeRetainedValue() else {
            return nil
        }
        for case let item as LSSharedFileListItem in snapshot as [AnyObject] {
            if let name = displayName(of: item) {
                // A denied volume is never read again, not even to look.
                guard !deniedVolumes.contains(name) else { continue }
                // Cheap filter before the resolving read: only an item named
                // like the wanted folder can be it.
                guard name == wantedName else { continue }
            }
            guard let resolved = LSSharedFileListItemCopyResolvedURL(
                item, resolutionFlags, nil
            )?.takeRetainedValue() else {
                continue
            }
            let resolvedURL = resolved as URL
            if !RemovableVolumeAccess(allowedRoots: [path]).allowsAccess(to: resolvedURL) {
                continue
            }
            if resolvedURL.standardizedFileURL.path == path {
                return item
            }
        }
        return nil
    }

    private static func favoritesList() -> LSSharedFileList? {
        let favoriteItemListID = kLSSharedFileListFavoriteItems.takeUnretainedValue()
        return LSSharedFileListCreate(kCFAllocatorDefault, favoriteItemListID, nil)?.takeRetainedValue()
    }

    /// Whether `folderURL` is currently present in the Finder Favorites sidebar.
    public static func isFolderInFavorites(_ folderURL: URL) -> Bool {
        guard let list = favoritesList() else { return false }
        return existingItem(in: list, matching: folderURL) != nil
    }

    /// Adds `folderURL` to the Finder sidebar Favorites, unless it is already
    /// present. This is a no-op on non-macOS platforms.
    public static func addFolderToFavorites(_ folderURL: URL) {
        guard let list = favoritesList() else { return }
        if existingItem(in: list, matching: folderURL) != nil {
            return // Already in favorites.
        }

        var seed: UInt32 = 0
        let snapshot = LSSharedFileListCopySnapshot(list, &seed)?.takeRetainedValue() as? [LSSharedFileListItem]
        // Anchor on the last real item in the current snapshot — never on the
        // kLSSharedFileListItemBeforeFirst/Last sentinel pointers, which crash
        // when Swift's ARC tries to retain them.
        guard let anchor = snapshot?.last else {
            return
        }

        let displayName = folderURL.lastPathComponent as CFString
        LSSharedFileListInsertItemURL(
            list,
            anchor,
            displayName,
            nil,
            folderURL as CFURL,
            nil,
            nil
        )
    }

    /// Removes `folderURL` from the Finder sidebar Favorites if present.
    /// This is a no-op on non-macOS platforms and when the folder is absent.
    public static func removeFolderFromFavorites(_ folderURL: URL) {
        guard let list = favoritesList(),
              let item = existingItem(in: list, matching: folderURL) else {
            return
        }
        LSSharedFileListItemRemove(list, item)
    }
}
#endif
