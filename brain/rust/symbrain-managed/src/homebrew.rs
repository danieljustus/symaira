//! Homebrew-owned copies of managed cores, detected without running `brew`.
//!
//! #1450: `symbrain setup` installs a core into `~/.symaira/bin` even when
//! Homebrew already provides the same binary in an equal or newer version, and
//! nothing says which copy actually runs. This module answers "does Homebrew
//! own a copy of `<binary>`" from the filesystem alone:
//!
//! * a copy is Homebrew-owned when `<prefix>/bin/<binary>` is a symlink into
//!   `<prefix>/Cellar/<formula>/<version>/…`, the layout `brew link` creates;
//!   casks link into `/Applications`, so they are not Homebrew-owned copies of
//!   a managed core and are reported as any other foreign copy;
//! * the version is read from the Cellar path and only when that is not
//!   parsable from the binary's own bounded `version --json` probe;
//! * prefixes come from `HOMEBREW_PREFIX` and, on macOS, from the default
//!   prefixes whose `bin` directory is on `PATH`. No prefix is probed
//!   unconditionally: a sandbox without Homebrew (CI, the frozen replay roots)
//!   therefore sees no Homebrew copy and prints nothing new.
//!
//! Nothing here writes. Homebrew-owned files are never modified or removed.

use std::cmp::Ordering;
use std::env;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use crate::version_probe::installed_version;

/// macOS install locations, only consulted when their `bin` is on `PATH`.
const DEFAULT_PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];

/// One Homebrew-owned copy of a binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomebrewCopy {
    /// The `<prefix>/bin/<binary>` link, i.e. the path a shell runs.
    pub path: PathBuf,
    /// Cellar version, or the binary's own report; empty when unknown.
    pub version: String,
}

/// Homebrew prefixes visible to this process, most specific first.
#[must_use]
pub fn homebrew_prefixes() -> Vec<PathBuf> {
    let homebrew_prefix = env::var_os("HOMEBREW_PREFIX");
    let path = env::var_os("PATH");
    prefixes_from(homebrew_prefix.as_deref(), path.as_deref())
}

/// Prefixes named by `HOMEBREW_PREFIX` and, on macOS, by default prefixes on
/// `PATH`.
///
/// A default prefix counts only while its `bin` directory is reachable, so a
/// machine without Homebrew on `PATH` reports no Homebrew copy. On other
/// platforms only the explicit prefix applies; no macOS path is assumed.
#[must_use]
pub fn prefixes_from(homebrew_prefix: Option<&OsStr>, path: Option<&OsStr>) -> Vec<PathBuf> {
    let mut prefixes = Vec::new();
    if let Some(prefix) = homebrew_prefix
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        prefixes.push(prefix);
    }
    if !cfg!(target_os = "macos") {
        return prefixes;
    }
    let Some(path) = path else { return prefixes };
    for directory in env::split_paths(path) {
        let Some(parent) = directory.parent() else {
            continue;
        };
        if directory.file_name() != Some(OsStr::new("bin"))
            || !DEFAULT_PREFIXES
                .iter()
                .any(|prefix| parent == Path::new(prefix))
        {
            continue;
        }
        let parent = parent.to_path_buf();
        if !prefixes.contains(&parent) {
            prefixes.push(parent);
        }
    }
    prefixes
}

/// The Homebrew copy of `binary` under one prefix, when the prefix links it
/// into its Cellar.
#[must_use]
pub fn homebrew_copy(prefix: &Path, binary: &str) -> Option<HomebrewCopy> {
    let path = prefix.join("bin").join(binary);
    let target = cellar_target(prefix, &path)?;
    let version = cellar_version(prefix, &target)
        .or_else(|| {
            installed_version(&prefix.join("bin"), binary)
                .ok()
                .filter(|version| !version.is_empty())
        })
        .unwrap_or_default();
    Some(HomebrewCopy { path, version })
}

/// Every Homebrew copy of `binary`, in prefix order.
#[must_use]
pub fn homebrew_copies(prefixes: &[PathBuf], binary: &str) -> Vec<HomebrewCopy> {
    prefixes
        .iter()
        .filter_map(|prefix| homebrew_copy(prefix, binary))
        .collect()
}

/// The newest copy that is equal to or newer than `pinned`.
#[must_use]
pub fn newest_satisfying<'a>(copies: &'a [HomebrewCopy], pinned: &str) -> Option<&'a HomebrewCopy> {
    copies
        .iter()
        .filter(|copy| version_at_least(&copy.version, pinned))
        .max_by(|left, right| compare_versions(&left.version, &right.version))
}

/// The Homebrew copy that makes a managed install of `binary` unnecessary,
/// searched in `prefixes`.
#[must_use]
pub fn newer_or_equal_homebrew_in(
    prefixes: &[PathBuf],
    binary: &str,
    pinned: &str,
) -> Option<HomebrewCopy> {
    let copies = homebrew_copies(prefixes, binary);
    newest_satisfying(&copies, pinned).cloned()
}

/// [`newer_or_equal_homebrew_in`] over the prefixes visible to this process.
#[must_use]
pub fn newer_or_equal_homebrew(binary: &str, pinned: &str) -> Option<HomebrewCopy> {
    newer_or_equal_homebrew_in(&homebrew_prefixes(), binary, pinned)
}

/// True when `candidate` is the same or a newer release than `pinned`.
///
/// Versions that do not parse as dotted numbers compare as unknown (`false`),
/// so an unreadable Homebrew copy never silently suppresses an install.
#[must_use]
pub fn version_at_least(candidate: &str, pinned: &str) -> bool {
    match (parse_version(candidate), parse_version(pinned)) {
        (Some(candidate), Some(pinned)) => candidate >= pinned,
        _ => false,
    }
}

fn compare_versions(left: &str, right: &str) -> Ordering {
    match (parse_version(left), parse_version(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        _ => Ordering::Equal,
    }
}

/// The symlink target of `candidate`, when it resolves inside
/// `<prefix>/Cellar/` and still exists.
fn cellar_target(prefix: &Path, candidate: &Path) -> Option<PathBuf> {
    let link = std::fs::read_link(candidate).ok()?;
    let target = if link.is_absolute() {
        link
    } else {
        candidate.parent()?.join(link)
    };
    let target = normalize(&target);
    let rest = target.strip_prefix(prefix).ok()?;
    let mut components = rest.components();
    if components.next()?.as_os_str() != "Cellar" || !target.exists() {
        return None;
    }
    Some(target)
}

/// `<prefix>/Cellar/<formula>/<version>/…` → `<version>`.
fn cellar_version(prefix: &Path, target: &Path) -> Option<String> {
    let rest = target.strip_prefix(prefix).ok()?;
    let mut components = rest.components();
    if components.next()?.as_os_str() != "Cellar" {
        return None;
    }
    let _formula = components.next()?;
    let version = components.next()?.as_os_str().to_str()?;
    is_version_like(version).then(|| version.to_string())
}

/// Lexical `..`/`.` removal; the paths involved need not exist yet.
fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn is_version_like(text: &str) -> bool {
    text.starts_with(|character: char| character.is_ascii_digit())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedVersion {
    numbers: Vec<u64>,
    prerelease: Option<String>,
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        let width = self.numbers.len().max(other.numbers.len());
        for index in 0..width {
            let left = self.numbers.get(index).copied().unwrap_or(0);
            let right = other.numbers.get(index).copied().unwrap_or(0);
            match left.cmp(&right) {
                Ordering::Equal => {}
                order => return order,
            }
        }
        match (&self.prerelease, &other.prerelease) {
            (None, None) => Ordering::Equal,
            // A pre-release sorts before the release it leads up to.
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(left), Some(right)) => left.cmp(right),
        }
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_version(text: &str) -> Option<ParsedVersion> {
    let text = text.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    let text = text.split('+').next()?;
    let (core, prerelease) = text
        .split_once('-')
        .map_or((text, None), |(core, pre)| (core, Some(pre.to_string())));
    if core.is_empty() {
        return None;
    }
    let mut numbers = Vec::new();
    for part in core.split('.') {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        numbers.push(digits.parse().ok()?);
    }
    Some(ParsedVersion {
        numbers,
        prerelease,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    fn prefix(root: &Path) -> PathBuf {
        root.join("brew")
    }

    /// Publishes `<root>/brew/bin/<binary>` as a Cellar link with a fake binary.
    fn link(root: &Path, binary: &str, version: &str) -> PathBuf {
        let brew = prefix(root);
        let cellar = brew.join("Cellar").join(binary).join(version).join("bin");
        fs::create_dir_all(&cellar).unwrap();
        let binary_path = cellar.join(binary);
        fs::write(&binary_path, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&binary_path, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(brew.join("bin")).unwrap();
        let link = brew.join("bin").join(binary);
        symlink(format!("../Cellar/{binary}/{version}/bin/{binary}"), &link).unwrap();
        link
    }

    #[test]
    fn prefixes_come_from_the_environment_and_defaults_on_path() {
        let explicit = prefixes_from(
            Some(OsStr::new("/custom/brew")),
            Some(OsStr::new("/usr/bin")),
        );
        assert_eq!(explicit, [PathBuf::from("/custom/brew")]);
        let empty = prefixes_from(None, Some(OsStr::new("/usr/bin")));
        if cfg!(target_os = "macos") {
            assert!(empty.is_empty(), "{empty:?}");
            let on_path = prefixes_from(
                None,
                Some(OsStr::new("/opt/homebrew/bin:/usr/bin:/usr/local/bin")),
            );
            assert_eq!(
                on_path,
                [PathBuf::from("/opt/homebrew"), PathBuf::from("/usr/local")]
            );
        } else {
            assert!(empty.is_empty(), "{empty:?}");
        }
        assert_eq!(
            prefixes_from(Some(OsStr::new("relative/brew")), None),
            [] as [PathBuf; 0]
        );
    }

    #[test]
    fn a_cellar_link_is_homebrew_owned_with_the_cellar_version() {
        let root = tempfile::tempdir().unwrap();
        let link_path = link(root.path(), "symvault", "0.25.0");
        let copy = homebrew_copy(&prefix(root.path()), "symvault").unwrap();
        assert_eq!(copy.path, link_path);
        assert_eq!(copy.version, "0.25.0");
    }

    #[test]
    fn copies_that_are_not_cellar_links_are_not_homebrew_owned() {
        let root = tempfile::tempdir().unwrap();
        let brew = prefix(root.path());
        let bin = brew.join("bin");
        fs::create_dir_all(&bin).unwrap();
        // A plain binary, a cask-style link into /Applications, and a dangling
        // Cellar link are all "not Homebrew-owned".
        fs::write(bin.join("symvault"), b"#!/bin/sh\n").unwrap();
        let app = root.path().join("Cockpit.app/Contents/MacOS/symcockpit");
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        fs::write(&app, b"#!/bin/sh\n").unwrap();
        symlink(&app, bin.join("symcockpit")).unwrap();
        let missing = brew.join("Cellar/symdesk/0.1.0/bin/symdesk");
        fs::create_dir_all(missing.parent().unwrap()).unwrap();
        symlink("../Cellar/symdesk/0.1.0/bin/symdesk", bin.join("symdesk")).unwrap();
        assert!(homebrew_copy(&brew, "symvault").is_none());
        assert!(homebrew_copy(&brew, "symcockpit").is_none());
        assert!(homebrew_copy(&brew, "symdesk").is_none());
        assert!(homebrew_copy(&brew, "absent").is_none());
    }

    #[test]
    fn an_unparsable_cellar_directory_falls_back_to_the_version_probe() {
        let root = tempfile::tempdir().unwrap();
        let brew = prefix(root.path());
        let cellar = brew.join("Cellar/symvault/latest/bin");
        fs::create_dir_all(&cellar).unwrap();
        let binary = cellar.join("symvault");
        fs::write(&binary, "#!/bin/sh\nprintf '{\"version\":\"0.24.1\"}\\n'\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(brew.join("bin")).unwrap();
        symlink(
            "../Cellar/symvault/latest/bin/symvault",
            brew.join("bin/symvault"),
        )
        .unwrap();
        let copy = homebrew_copy(&brew, "symvault").unwrap();
        assert_eq!(copy.version, "0.24.1");
    }

    #[test]
    fn versions_compare_numerically_and_prereleases_sort_first() {
        for (candidate, pinned, expected) in [
            ("0.25.0", "0.24.1", true),
            ("0.24.1", "0.24.1", true),
            ("v0.24.1", "0.24.1", true),
            ("0.24.0", "0.24.1", false),
            ("0.9.0", "0.10.0", false),
            ("1.0", "1.0.0", true),
            ("0.8.0", "0.8.0-dev", true),
            ("0.8.0-dev", "0.8.0", false),
            ("dev", "0.8.0", false),
            ("", "0.8.0", false),
            ("0.25.0", "dev", false),
        ] {
            assert_eq!(
                version_at_least(candidate, pinned),
                expected,
                "{candidate} >= {pinned}"
            );
        }
    }

    #[test]
    fn the_newest_satisfying_copy_wins() {
        let copies = [
            HomebrewCopy {
                path: PathBuf::from("/a/bin/symvault"),
                version: "0.22.0".to_string(),
            },
            HomebrewCopy {
                path: PathBuf::from("/b/bin/symvault"),
                version: "0.26.0".to_string(),
            },
            HomebrewCopy {
                path: PathBuf::from("/c/bin/symvault"),
                version: "0.24.1".to_string(),
            },
        ];
        let newest = newest_satisfying(&copies, "0.24.1").unwrap();
        assert_eq!(newest.version, "0.26.0");
        assert!(newest_satisfying(&copies, "0.27.0").is_none());
        assert!(newest_satisfying(&[], "0.1.0").is_none());
    }

    #[test]
    fn every_prefix_is_reported_in_order() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        link(first.path(), "symvault", "0.24.1");
        link(second.path(), "symvault", "0.25.0");
        let prefixes = [prefix(first.path()), prefix(second.path())];
        let copies = homebrew_copies(&prefixes, "symvault");
        assert_eq!(copies.len(), 2);
        assert_eq!(copies[0].version, "0.24.1");
        assert_eq!(copies[1].version, "0.25.0");
    }
}
