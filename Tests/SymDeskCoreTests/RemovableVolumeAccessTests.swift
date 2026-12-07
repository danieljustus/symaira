import Foundation
import XCTest
@testable import SymDeskCore

/// macOS raises its removable-volume prompt on the first access to any path
/// below `/Volumes` and blocks every other process's I/O on that device until
/// it is answered (issue #1409). These pin the restriction: a path is only
/// reachable when the user configured a root on it, and a denied volume is not
/// probed again.
final class RemovableVolumeAccessTests: XCTestCase {

    // MARK: - Classification

    func testInternalPathIsAlwaysAllowed() {
        let access = RemovableVolumeAccess()
        XCTAssertEqual(access.location(ofPath: "/Users/daniel/Documents/Vault"), .internalDisk)
        XCTAssertTrue(access.allowsAccess(toPath: "/Users/daniel/Documents/Vault"))
    }

    func testFirmlinkedSystemVolumesAreInternal() {
        // `/System/Volumes/...` is the boot volume, not a removable device.
        let access = RemovableVolumeAccess()
        XCTAssertEqual(access.location(ofPath: "/System/Volumes/Data/Users/daniel"), .internalDisk)
    }

    func testExternalPathWithoutConfiguredRootIsRefused() {
        let access = RemovableVolumeAccess()
        XCTAssertEqual(access.location(ofPath: "/Volumes/1TB_NVMe_SN850X/Vault"), .removable(volume: "1TB_NVMe_SN850X"))
        XCTAssertFalse(
            access.allowsAccess(toPath: "/Volumes/1TB_NVMe_SN850X/Vault"),
            "an unconfigured volume must not be touched"
        )
    }

    func testExternalPathInsideConfiguredRootIsAllowed() {
        let access = RemovableVolumeAccess(allowedRoots: ["/Volumes/1TB_NVMe_SN850X/Vault"])
        XCTAssertTrue(access.allowsAccess(toPath: "/Volumes/1TB_NVMe_SN850X/Vault"))
        XCTAssertTrue(access.allowsAccess(toPath: "/Volumes/1TB_NVMe_SN850X/Vault/notes/today.md"))
    }

    func testConfiguredRootDoesNotAllowSiblings() {
        let access = RemovableVolumeAccess(allowedRoots: ["/Volumes/1TB_NVMe_SN850X/Vault"])
        XCTAssertFalse(
            access.allowsAccess(toPath: "/Volumes/1TB_NVMe_SN850X/Vault2"),
            "a prefix match must not widen the configured root"
        )
        XCTAssertFalse(access.allowsAccess(toPath: "/Volumes/1TB_NVMe_SN850X"))
    }

    func testDeniedVolumeStaysRefusedEvenInsideConfiguredRoot() {
        let access = RemovableVolumeAccess(
            allowedRoots: ["/Volumes/NVMe/Vault"],
            deniedVolumes: ["NVMe"]
        )
        XCTAssertFalse(access.allowsAccess(toPath: "/Volumes/NVMe/Vault"))
    }

    func testTrailingSlashAndRelativeComponentsAreNormalised() {
        let access = RemovableVolumeAccess(allowedRoots: ["/Volumes/NVMe/Vault/"])
        XCTAssertTrue(access.allowsAccess(toPath: "/Volumes/NVMe/./Vault/notes"))
    }

    func testEmptyPathClassification() {
        XCTAssertNil(RemovableVolumeAccess.volumeName(forPath: ""))
        XCTAssertNil(RemovableVolumeAccess.volumeName(forPath: "/Volumes"))
    }

    // MARK: - Denial store

    func testDenialsPersistAndClear() {
        let defaults = InMemoryPreferenceStore()
        let denials = RemovableVolumeDenials(defaults: defaults)

        XCTAssertTrue(denials.volumes().isEmpty)
        denials.record("NVMe")
        XCTAssertEqual(denials.volumes(), ["NVMe"])
        XCTAssertEqual(
            RemovableVolumeDenials(defaults: defaults).volumes(),
            ["NVMe"],
            "a second launch must see the recorded denial"
        )

        denials.clear("NVMe")
        XCTAssertTrue(denials.volumes().isEmpty)
    }

    func testEmptyVolumeNameIsNotRecorded() {
        let denials = RemovableVolumeDenials(defaults: InMemoryPreferenceStore())
        denials.record("   ")
        XCTAssertTrue(denials.volumes().isEmpty, "a failed classification must not block every device")
    }

    // MARK: - Vault probe

    func testDeniedVolumeIsReportedWithoutProbing() {
        let path = "/Volumes/NotMounted/Vault"
        let access = RemovableVolumeAccess(allowedRoots: [path], deniedVolumes: ["NotMounted"])
        var probes = 0

        let state = VaultFolderProbe.state(for: path, access: access) { _ in
            probes += 1
            return .directory
        }

        XCTAssertEqual(state, .denied(volume: "NotMounted"))
        XCTAssertEqual(probes, 0, "a denied volume must never be probed again")
    }

    func testPermissionFailureOnAVolumeBecomesADenial() {
        let access = RemovableVolumeAccess(allowedRoots: ["/Volumes/NVMe/Vault"])
        let state = VaultFolderProbe.state(
            for: "/Volumes/NVMe/Vault",
            access: access
        ) { _ in .permissionDenied }

        XCTAssertEqual(state, .denied(volume: "NVMe"))
    }

    func testPermissionFailureOnAnInternalDiskIsNotAVolumeDenial() {
        let state = VaultFolderProbe.state(
            for: "/Users/daniel/Documents/Vault",
            access: RemovableVolumeAccess()
        ) { _ in .permissionDenied }

        XCTAssertEqual(state, .denied(volume: nil))
    }

    func testMissingAndAvailableStates() {
        let path = "/Users/daniel/Documents/Vault"
        let access = RemovableVolumeAccess()

        XCTAssertEqual(
            VaultFolderProbe.state(for: path, access: access) { _ in .directory },
            .available
        )
        XCTAssertEqual(
            VaultFolderProbe.state(for: path, access: access) { _ in .absent },
            .missing
        )
        XCTAssertEqual(
            VaultFolderProbe.state(for: path, access: access) { _ in .notDirectory },
            .missing
        )
        XCTAssertEqual(VaultFolderProbe.state(for: "", access: access), .missing)
    }

    func testVaultAccessStateRecordsADenialSoTheNextLaunchSkipsTheVolume() throws {
        let defaults = InMemoryPreferenceStore()
        RemovableVolumeDenials(defaults: defaults).record("NotMounted")

        // The path does not exist. A probe would report `.missing`; getting
        // `.denied` proves the recorded denial short-circuits it.
        let state = VaultConfig.vaultAccessState(
            for: "/Volumes/NotMounted/Vault",
            defaults: defaults
        )

        XCTAssertEqual(state, .denied(volume: "NotMounted"))
    }

    func testVaultAccessStateReportsAMissingInternalFolder() {
        let path = "/Users/daniel/\(UUID().uuidString)-no-such-vault"
        XCTAssertEqual(
            VaultConfig.vaultAccessState(for: path, defaults: InMemoryPreferenceStore()),
            .missing
        )
    }

    // MARK: - Error classification

    func testPermissionErrorsAreRecognised() {
        XCTAssertTrue(VaultFolderProbe.isPermissionDenial(
            NSError(domain: NSCocoaErrorDomain, code: NSFileReadNoPermissionError)
        ))
        XCTAssertTrue(VaultFolderProbe.isPermissionDenial(
            NSError(domain: NSPOSIXErrorDomain, code: Int(EACCES))
        ))
        XCTAssertTrue(VaultFolderProbe.isPermissionDenial(
            NSError(domain: NSPOSIXErrorDomain, code: Int(EPERM))
        ))
        XCTAssertFalse(VaultFolderProbe.isPermissionDenial(
            NSError(domain: NSCocoaErrorDomain, code: NSFileNoSuchFileError)
        ))
    }
}
