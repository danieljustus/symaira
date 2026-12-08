//! Duplicate copies of a managed core (#1450).
//!
//! `symbrain setup` installs `symcockpit` and `symvault` into `~/.symaira/bin`
//! even when Homebrew already owns the same binary, so a user can end up with
//! an older managed copy that shadows — or is shadowed by — the Homebrew one,
//! and nothing says which copy the broker actually starts. This check reports
//! each core that exists more than once, with path, version, owner and the copy
//! the broker resolution uses. It is a warning: nothing is deleted or
//! modified, and the doctor exit status is unchanged.
//!
//! Cores that no longer ship as managed downloads (`symdesk`, `symbrowse`) are
//! reported once by `doctor_superseded`, which already names the winning copy,
//! so they are not repeated here.

use std::fs;
use std::path::{Path, PathBuf};

use symbrain_managed::{
    HomebrewCopy, Manifest, homebrew_copies, homebrew_prefixes, installed_version,
};

use super::doctor_core::probe_version;
use super::doctor_types::{CopyCheck, DuplicateCoreCheck};

pub(super) fn check_duplicate_cores(managed_dir: &Path) -> Vec<DuplicateCoreCheck> {
    let prefixes = homebrew_prefixes();
    // Without a visible Homebrew prefix there is nothing to compare against, and
    // a sandbox (CI, the frozen replay roots) stays silent.
    if prefixes.is_empty() {
        return Vec::new();
    }
    let Ok(manifest) = Manifest::load_embedded() else {
        return Vec::new();
    };
    let mut checks = manifest
        .cores
        .values()
        .filter_map(|core| describe(managed_dir, &prefixes, &core.binary_name))
        .collect::<Vec<_>>();
    checks.sort_by(|left, right| left.name.cmp(&right.name));
    checks
}

fn describe(managed_dir: &Path, prefixes: &[PathBuf], binary: &str) -> Option<DuplicateCoreCheck> {
    let managed_path = managed_dir.join(binary);
    let metadata = fs::symlink_metadata(&managed_path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let homebrew = homebrew_copies(prefixes, binary);
    if homebrew.is_empty() {
        return None;
    }
    let mut copies = vec![CopyCheck {
        path: managed_path.display().to_string(),
        version: installed_version(managed_dir, binary).unwrap_or_default(),
        owner: "managed".to_string(),
    }];
    copies.extend(homebrew.iter().map(homebrew_check));
    // The same resolution the broker uses, so doctor cannot disagree with the
    // process that actually starts.
    let used = symbrain_broker::discover(binary, "").ok();
    let used_owner = used.as_deref().map_or_else(String::new, |path| {
        owner_of(Path::new(path), managed_dir, prefixes).to_string()
    });
    if let Some(used_path) = used.as_deref().map(Path::new)
        && !copies.iter().any(|copy| Path::new(&copy.path) == used_path)
    {
        copies.push(CopyCheck {
            path: used_path.display().to_string(),
            version: probe_version(used_path).unwrap_or_default(),
            owner: used_owner.clone(),
        });
    }
    Some(DuplicateCoreCheck {
        name: binary.to_string(),
        copies,
        used: used.unwrap_or_default(),
        used_owner,
    })
}

fn homebrew_check(copy: &HomebrewCopy) -> CopyCheck {
    CopyCheck {
        path: copy.path.display().to_string(),
        version: copy.version.clone(),
        owner: "homebrew".to_string(),
    }
}

/// Which owner a resolved copy belongs to, by the directory it lives in.
fn owner_of(path: &Path, managed_dir: &Path, prefixes: &[PathBuf]) -> &'static str {
    if path.parent() == Some(managed_dir) {
        "managed"
    } else if prefixes
        .iter()
        .any(|prefix| path.parent() == Some(prefix.join("bin").as_path()))
    {
        "homebrew"
    } else {
        "other"
    }
}
