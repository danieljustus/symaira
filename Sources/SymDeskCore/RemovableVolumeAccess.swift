import Foundation

/// Where a path lives, as far as macOS's removable-volume privacy prompt is
/// concerned (`kTCCServiceSystemPolicyRemovableVolumes`, shown as
/// "„Symaira" möchte Zugriff auf Dateien auf einem Wechselmedium.").
public enum VolumeLocation: Equatable, Sendable {
    /// Anything outside `/Volumes`, including the firmlinked
    /// `/System/Volumes/...` tree, which is part of the boot volume.
    case internalDisk
    /// A mounted external device, identified by its name below `/Volumes`.
    case removable(volume: String)
}

/// Decides which paths Symaira may touch without the user having configured
/// them (issue #1409).
///
/// macOS raises the removable-volume prompt on the first filesystem access to
/// any path below `/Volumes`. While that prompt is pending, every I/O on that
/// device blocks — for the whole Mac, not only for this app: on 2026-11-22 it
/// stalled a Docker engine whose data lives on the same NVMe. So a scan, a
/// `stat`, a bookmark resolution or a Finder-sidebar enumeration that wanders
/// onto a mounted volume is not a cosmetic annoyance.
///
/// The rule this type encodes:
///
/// 1. Paths outside `/Volumes` are always reachable.
/// 2. A path below `/Volumes` is reachable only when the user configured a
///    root on it (the vault, a sync folder, …).
/// 3. A volume macOS already denied is never touched again, not even through
///    a configured root, until the user clears the denial by picking a folder
///    on it again.
public struct RemovableVolumeAccess: Equatable, Sendable {
    /// The mount-point directory for external devices.
    public static let volumesRoot = "/Volumes"

    /// Paths the user actually configured. Only paths at or below one of
    /// these roots are reachable on an external volume.
    public let allowedRoots: [String]

    /// Volume names macOS denied earlier; see ``RemovableVolumeDenials``.
    public let deniedVolumes: Set<String>

    public init(allowedRoots: [String] = [], deniedVolumes: Set<String> = []) {
        self.allowedRoots = allowedRoots.map(Self.standardized)
        self.deniedVolumes = deniedVolumes
    }

    /// The volume name for a path below `/Volumes`, or `nil` for an internal
    /// path. The check is lexical: it never stats the file system, which is
    /// the whole point — classifying a path must not be what wakes a device.
    public static func volumeName(forPath path: String) -> String? {
        let normalized = standardized(path)
        let prefix = volumesRoot + "/"
        guard normalized.hasPrefix(prefix) else { return nil }
        let rest = normalized.dropFirst(prefix.count)
        guard let name = rest.split(separator: "/", omittingEmptySubsequences: true).first else {
            return nil
        }
        return String(name)
    }

    public func location(ofPath path: String) -> VolumeLocation {
        guard let name = Self.volumeName(forPath: path) else { return .internalDisk }
        return .removable(volume: name)
    }

    public func location(of url: URL) -> VolumeLocation {
        location(ofPath: url.path)
    }

    /// Whether macOS denied this volume earlier in the app's history.
    public func isDenied(volume: String) -> Bool {
        deniedVolumes.contains(volume)
    }

    /// Whether `path` may be read, written or watched right now.
    public func allowsAccess(toPath path: String) -> Bool {
        switch location(ofPath: path) {
        case .internalDisk:
            return true
        case .removable(let volume):
            if isDenied(volume: volume) { return false }
            let normalized = Self.standardized(path)
            return allowedRoots.contains { root in
                root == normalized || normalized.hasPrefix(root.hasSuffix("/") ? root : root + "/")
            }
        }
    }

    public func allowsAccess(to url: URL) -> Bool {
        allowsAccess(toPath: url.path)
    }

    /// Whether the user configured a root on this path's volume, i.e. whether
    /// an access attempt on it is legitimate rather than incidental.
    public func isConfigured(_ path: String) -> Bool {
        guard case .removable = location(ofPath: path) else { return true }
        let normalized = Self.standardized(path)
        return allowedRoots.contains { root in
            root == normalized || normalized.hasPrefix(root.hasSuffix("/") ? root : root + "/")
        }
    }

    /// Lexical normalisation only — no symlink or volume resolution, which
    /// would itself touch the device.
    static func standardized(_ path: String) -> String {
        let expanded: String
        if path == "~" {
            expanded = NSHomeDirectory()
        } else if path.hasPrefix("~/") {
            expanded = NSHomeDirectory() + String(path.dropFirst())
        } else {
            expanded = path
        }
        return URL(fileURLWithPath: expanded).standardizedFileURL.path
    }
}

/// Remembers the volumes macOS refused, so a denial is answered once and not
/// asked again on every launch or scan (issue #1409).
///
/// macOS caches the decision in TCC, but Symaira must not re-run the access
/// that produced it: a denied volume still blocks other processes' I/O while
/// the request is pending, and a repeated request is indistinguishable from a
/// first one from the user's point of view.
public struct RemovableVolumeDenials {
    /// UserDefaults key holding the denied volume names.
    public static let defaultsKey = "symdesk.removableVolumeDenials.v1"

    private let defaults: any PreferenceKeyValueStoring

    public init(defaults: any PreferenceKeyValueStoring = UserDefaults.standard) {
        self.defaults = defaults
    }

    /// The volume names currently treated as denied.
    public func volumes() -> Set<String> {
        let stored = defaults.object(forKey: Self.defaultsKey) as? [String] ?? []
        return Set(stored)
    }

    /// Adds `volume` to the denied set. Ignores an empty name so a failed
    /// classification never blocks every external device at once.
    public func record(_ volume: String) {
        let name = volume.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        var current = volumes()
        guard current.insert(name).inserted else { return }
        defaults.set(current.sorted(), forKey: Self.defaultsKey)
    }

    /// Forgets one volume. Used when the user picks a folder on it again in a
    /// panel, which is the moment macOS hands out fresh access.
    public func clear(_ volume: String) {
        var current = volumes()
        guard current.remove(volume) != nil else { return }
        if current.isEmpty {
            defaults.removeObject(forKey: Self.defaultsKey)
        } else {
            defaults.set(current.sorted(), forKey: Self.defaultsKey)
        }
    }

    /// Forgets every denial.
    public func clearAll() {
        defaults.removeObject(forKey: Self.defaultsKey)
    }
}

/// The decision about a configured vault folder, without touching a volume
/// that macOS denied.
public enum VaultAccessState: Equatable, Sendable {
    case available
    case missing
    /// macOS refused the read. `volume` is set for a path below `/Volumes`.
    case denied(volume: String?)
}

/// One cheap file-system probe that distinguishes "gone" from "macOS refused".
public enum VaultFolderProbe {
    public enum Result: Equatable, Sendable {
        case directory
        case notDirectory
        case absent
        case permissionDenied
    }

    /// `FileManager.fileExists(atPath:)` reports `false` both for a deleted
    /// folder and for a TCC refusal, which is why a denied volume used to be
    /// presented as a deleted vault. `attributesOfItem` reports the error.
    public static func probe(_ path: String) -> Result {
        do {
            let attributes = try FileManager.default.attributesOfItem(atPath: path)
            let type = attributes[.type] as? FileAttributeType
            return type == .typeDirectory ? .directory : .notDirectory
        } catch {
            return isPermissionDenial(error) ? .permissionDenied : .absent
        }
    }

    /// Classifies a probe result against the access policy. A denied volume is
    /// reported without any file-system access at all.
    public static func state(
        for path: String,
        access: RemovableVolumeAccess,
        probe: (String) -> Result = VaultFolderProbe.probe
    ) -> VaultAccessState {
        guard !path.isEmpty else { return .missing }

        if case .removable(let volume) = access.location(ofPath: path),
           access.isDenied(volume: volume) {
            return .denied(volume: volume)
        }

        switch probe(path) {
        case .directory:
            return .available
        case .notDirectory, .absent:
            return .missing
        case .permissionDenied:
            if case .removable(let volume) = access.location(ofPath: path) {
                return .denied(volume: volume)
            }
            return .denied(volume: nil)
        }
    }

    /// TCC refusals surface as `NSCocoaErrorDomain`/`NSFileReadNoPermissionError`
    /// or as `EPERM`/`EACCES` from the POSIX layer.
    static func isPermissionDenial(_ error: Error) -> Bool {
        let nsError = error as NSError
        if nsError.domain == NSCocoaErrorDomain,
           nsError.code == NSFileReadNoPermissionError || nsError.code == NSFileWriteNoPermissionError {
            return true
        }
        if nsError.domain == NSPOSIXErrorDomain,
           nsError.code == Int(EPERM) || nsError.code == Int(EACCES) {
            return true
        }
        if let underlying = nsError.userInfo[NSUnderlyingErrorKey] as? NSError,
           underlying.domain == NSPOSIXErrorDomain,
           underlying.code == Int(EPERM) || underlying.code == Int(EACCES) {
            return true
        }
        return false
    }
}
