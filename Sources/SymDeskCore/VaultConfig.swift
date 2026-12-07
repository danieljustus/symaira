import Foundation

/// Manages the vault location configuration for SymDesk.
///
/// Stores the chosen vault path in UserDefaults along with a security-scoped
/// bookmark so the path persists across app restarts even under sandboxing.
/// Every CLI invocation appends `--vault <path>` when a vault is configured.
public struct VaultConfig {

    // MARK: - UserDefaults Keys

    // Kept internal so the registry migration reads the legacy keys from one source.
    enum Key {
        static let vaultPath = "symdesk.vaultPath"
        static let vaultBookmark = "symdesk.vaultBookmark"
        static let isDemoMode = "symdesk.isDemoMode"
        static let finderFavoritesEnabled = "symdesk.finderFavoritesEnabled"
    }

    // MARK: - Public API

    /// Returns the currently configured vault path, or `nil` if no vault is set.
    ///
    /// If a security-scoped bookmark was saved, the bookmark is resolved first
    /// and the resolved path is returned.  If bookmark resolution fails the
    /// stored string path is returned as a fallback.
    public static func vaultPath() -> String? {
        let storedPath = UserDefaults.standard.string(forKey: Key.vaultPath)
        // A volume macOS already denied is never touched again (#1409):
        // resolving the bookmark would stat `/Volumes/...` on every launch,
        // and while that request is pending every I/O on the device blocks.
        // The stored string path is enough to report the blocked state.
        if let storedPath, !storedPath.isEmpty,
           let volume = RemovableVolumeAccess.volumeName(forPath: storedPath),
           RemovableVolumeDenials().volumes().contains(volume) {
            return storedPath
        }

        // Try bookmark resolution first (works under sandbox)
        if let bookmarkData = UserDefaults.standard.data(forKey: Key.vaultBookmark) {
            var isStale = false
            do {
                let url = try URL(
                    resolvingBookmarkData: bookmarkData,
                    options: [],
                    relativeTo: nil,
                    bookmarkDataIsStale: &isStale
                )
                if isStale {
                    // Re-save a fresh bookmark
                    saveBookmark(for: url)
                }
                return url.path
            } catch {
                // Bookmark resolution failed; fall through to string fallback
            }
        }

        return storedPath?.isEmpty == true ? nil : storedPath
    }

    /// The state of a configured local vault folder, classified so a volume
    /// macOS denied is reported as such instead of as a deleted folder, and is
    /// not probed again once the denial is known (#1409).
    public static func vaultAccessState(
        for path: String,
        defaults: any PreferenceKeyValueStoring = UserDefaults.standard
    ) -> VaultAccessState {
        let denials = RemovableVolumeDenials(defaults: defaults)
        let access = RemovableVolumeAccess(allowedRoots: [path], deniedVolumes: denials.volumes())
        let state = VaultFolderProbe.state(for: path, access: access)
        if case .denied(let volume) = state, let volume {
            denials.record(volume)
        }
        return state
    }

    /// A configured local vault that macOS currently refuses to open.
    public struct BlockedVault: Equatable, Sendable {
        public let path: String
        /// The denied volume name, or `nil` for a folder-level refusal.
        public let volume: String?

        public init(path: String, volume: String?) {
            self.path = path
            self.volume = volume
        }
    }

    /// The configured local vault when macOS denies access to it.
    ///
    /// Nil for a remote or unconfigured vault. A missing folder is *not* a
    /// blocked vault: it is reported through ``missingLocalVaultPath``.
    public static var blockedLocalVault: BlockedVault? {
        guard !ServerConnectionConfig.hasConnection else { return nil }
        guard let path = vaultPath() else { return nil }
        guard case .denied(let volume) = vaultAccessState(for: path) else { return nil }
        return BlockedVault(path: path, volume: volume)
    }

    /// Forgets a recorded volume denial so the next probe asks macOS again.
    /// Called when the user picks a folder on that volume in a panel, which is
    /// when macOS hands out fresh access.
    public static func clearVolumeDenial(volume: String?) {
        guard let volume else { return }
        RemovableVolumeDenials().clear(volume)
    }

    /// Whether the user is currently in demo mode.
    public static var isDemoMode: Bool {
        UserDefaults.standard.bool(forKey: Key.isDemoMode)
    }

    /// Whether a vault has been configured (either real or demo).
    public static var hasConfiguredVault: Bool {
        vaultPath() != nil || ServerConnectionConfig.hasConnection
    }

    /// Whether `path` cannot be opened as a vault because nothing is there any
    /// more, or what is there is not a directory.
    ///
    /// Restoring a vault whose folder had been deleted presented it as a
    /// valid, empty vault and invited the user to create notes inside a
    /// directory that no longer exists (issue #444).
    public static func isVaultDirectoryMissing(_ path: String) -> Bool {
        guard !path.isEmpty else { return true }
        var isDirectory: ObjCBool = false
        let exists = FileManager.default.fileExists(atPath: path, isDirectory: &isDirectory)
        return !(exists && isDirectory.boolValue)
    }

    /// The configured local vault path when its folder is gone.
    ///
    /// Nil when no local vault is configured, when a server connection is
    /// active (there is no local folder to check), or when the folder is
    /// present — so a genuinely empty but existing vault is unaffected.
    public static var missingLocalVaultPath: String? {
        guard !ServerConnectionConfig.hasConnection else { return nil }
        guard let path = vaultPath() else { return nil }
        // A denied volume is reported by ``blockedLocalVault``; claiming the
        // folder is gone would invite the user to "restore" a vault that is
        // still there (#1409).
        switch vaultAccessState(for: path) {
        case .available, .denied:
            return nil
        case .missing:
            return path
        }
    }

    /// Save a chosen vault folder URL. Stores both a security-scoped bookmark
    /// (for sandbox persistence) and the plain string path.
    public static func setVault(url: URL) {
        ServerConnectionConfig.reset()
        // The panel just granted access to this folder, so a denial recorded
        // for its volume no longer applies (#1409).
        clearVolumeDenial(volume: RemovableVolumeAccess.volumeName(forPath: url.path))
        let accessGranted = url.startAccessingSecurityScopedResource()
        defer {
            if accessGranted { url.stopAccessingSecurityScopedResource() }
        }
        saveBookmark(for: url)
        UserDefaults.standard.set(url.path, forKey: Key.vaultPath)
        UserDefaults.standard.set(false, forKey: Key.isDemoMode)
        registerActiveVault(name: nil, path: url.path, isDemoMode: false)
        if finderFavoritesEnabled {
            registerInFinderFavorites(url)
        }
    }

    /// Mark the current vault as demo mode and save the path.
    public static func setDemoVault(url: URL) {
        ServerConnectionConfig.reset()
        let accessGranted = url.startAccessingSecurityScopedResource()
        defer {
            if accessGranted { url.stopAccessingSecurityScopedResource() }
        }
        saveBookmark(for: url)
        UserDefaults.standard.set(url.path, forKey: Key.vaultPath)
        UserDefaults.standard.set(true, forKey: Key.isDemoMode)
        registerActiveVault(name: nil, path: url.path, isDemoMode: true)
        if finderFavoritesEnabled {
            registerInFinderFavorites(url)
        }
    }

    /// Activates a registry entry as the current vault: writes the legacy
    /// single-vault keys (path, bookmark, demo flag) from the entry so every
    /// existing `--vault`-based code path keeps working, records the entry as
    /// last opened, and clears any server connection.
    ///
    /// The registry entry itself is owned by `VaultRegistry`; this method only
    /// makes it the *active* vault (issue #296).
    @discardableResult
    public static func activate(_ entry: VaultEntry) -> VaultEntry {
        if entry.kind == .local {
            // Local and server mode exclude each other; activating a local
            // vault clears any server connection. A server entry never resets
            // the server config here — the server connection owns that mode.
            ServerConnectionConfig.reset()
            // Picking a vault is user consent: a denial recorded for its
            // volume is re-asked once instead of being applied forever.
            clearVolumeDenial(volume: entry.path.flatMap(RemovableVolumeAccess.volumeName(forPath:)))
            applyLocalKeys(entry, defaults: UserDefaults.standard)
        }
        let registry = VaultRegistry()
        return registry.recordOpened(entry.id) ?? entry
    }

    /// Writes the legacy single-vault keys from a local registry entry.
    /// Internal so tests can exercise the key mapping without touching the
    /// real UserDefaults or the Keychain.
    static func applyLocalKeys(_ entry: VaultEntry, defaults: any PreferenceKeyValueStoring) {
        if let bookmark = entry.bookmarkData {
            defaults.set(bookmark, forKey: Key.vaultBookmark)
        }
        if let path = entry.path {
            defaults.set(path, forKey: Key.vaultPath)
        }
        defaults.set(entry.isDemoMode, forKey: Key.isDemoMode)
    }

    /// Adds the currently configured local vault to the registry if it is not
    /// already present. Called by the onboarding flow after `setVault` /
    /// `setDemoVault` so the first vault becomes a named registry entry.
    private static func registerActiveVault(name: String?, path: String, isDemoMode: Bool) {
        let registry = VaultRegistry()
        let bookmark = UserDefaults.standard.data(forKey: Key.vaultBookmark)
        _ = registry.registerLocal(
            name: name ?? URL(fileURLWithPath: path).lastPathComponent,
            path: path,
            bookmarkData: bookmark,
            isDemoMode: isDemoMode
        )
    }

    /// Reset the vault configuration — used by Settings to re-enter onboarding.
    public static func reset() {
        if let path = vaultPath() {
            unregisterFromFinderFavorites(URL(fileURLWithPath: path))
        }
		resetLocalVault()
		ServerConnectionConfig.reset()
	}

	static func resetLocalVault() {
        UserDefaults.standard.removeObject(forKey: Key.vaultPath)
        UserDefaults.standard.removeObject(forKey: Key.vaultBookmark)
        UserDefaults.standard.removeObject(forKey: Key.isDemoMode)
    }

    // MARK: - Finder Favorites (opt-in, see issue #299)

    /// Whether the current vault should be kept registered in Finder's
    /// Favorites sidebar. Off by default — the user opts in explicitly.
    public static var finderFavoritesEnabled: Bool {
        get { UserDefaults.standard.bool(forKey: Key.finderFavoritesEnabled) }
        set {
            UserDefaults.standard.set(newValue, forKey: Key.finderFavoritesEnabled)
            guard let path = vaultPath() else { return }
            let url = URL(fileURLWithPath: path)
            if newValue {
                registerInFinderFavorites(url)
            } else {
                unregisterFromFinderFavorites(url)
            }
        }
    }

    /// Whether the current vault is present in Finder's Favorites sidebar
    /// right now. Used to detect a manual removal by the user so it is
    /// respected instead of silently re-adding the entry.
    public static func isVaultInFinderFavorites() -> Bool {
#if os(macOS)
        guard let path = vaultPath() else { return false }
        return FinderFavorites.isFolderInFavorites(URL(fileURLWithPath: path))
#else
        return false
#endif
    }

    /// Call once per launch after the vault is known. If the setting is
    /// enabled but the entry was removed manually from Finder since then,
    /// this respects that removal instead of re-adding it.
    ///
    /// Skipped unless the vault folder is actually readable: a launch-time
    /// sidebar scan for a vault macOS refuses to open only produces another
    /// removable-volume request (issue #1409).
    public static func reconcileFinderFavoritesOnLaunch() {
        guard finderFavoritesEnabled, let path = vaultPath() else { return }
        guard case .available = vaultAccessState(for: path) else { return }
        if !isVaultInFinderFavorites() {
            UserDefaults.standard.set(false, forKey: Key.finderFavoritesEnabled)
        }
    }

    // MARK: - Security-Scoped Bookmarks

    private static func saveBookmark(for url: URL) {
        let accessGranted = url.startAccessingSecurityScopedResource()
        defer {
            if accessGranted { url.stopAccessingSecurityScopedResource() }
        }
        guard let data = try? url.bookmarkData(
            options: .withSecurityScope,
            includingResourceValuesForKeys: nil,
            relativeTo: nil
        ) else { return }
        UserDefaults.standard.set(data, forKey: Key.vaultBookmark)
    }

    /// Adds `url` to Finder's Favorites sidebar so the vault folder is
    /// always one click away.  This is a no‑op when the folder is already
    /// in the sidebar.
    static func registerInFinderFavorites(_ url: URL) {
#if os(macOS)
        FinderFavorites.addFolderToFavorites(url)
#endif
    }

    /// Removes `url` from Finder's Favorites sidebar.
    static func unregisterFromFinderFavorites(_ url: URL) {
#if os(macOS)
        FinderFavorites.removeFolderFromFavorites(url)
#endif
    }
}
