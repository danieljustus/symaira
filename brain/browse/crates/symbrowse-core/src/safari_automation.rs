//! Who holds Safari's single automation session.
//!
//! Safari permits exactly one automation session at a time. While another
//! client owns it (`safaridriver --mcp`, Apple's Safari MCP server, or a stale
//! `safaridriver --bidi` driver from an earlier run), a second `safaridriver`
//! answers the session request only after its own 30 s timeout — Apple's
//! response cannot tell the two causes apart. Both the daemon and `symbrowse
//! doctor` therefore need the same cheap, read-only view of the running
//! drivers; it lives here so the CLI does not have to depend on the macOS-only
//! engine crate.
//!
//! The probe never starts, signals or otherwise touches a driver. It reads the
//! process table only, which is what lets `safari-bidi` fail fast instead of
//! waiting out Apple's timeout.

use std::{
    fmt,
    path::{Path, PathBuf},
    process::Command,
};

/// Installed location of Apple's WebDriver/automation driver.
pub const SAFARIDRIVER_PATH: &str = "/usr/bin/safaridriver";
/// Process name the automation driver reports in the process table.
pub const SAFARIDRIVER_NAME: &str = "safaridriver";

/// The automation surface a running driver exposes, derived from its argv.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutomationMode {
    /// `safaridriver --mcp`: Apple's Safari MCP server.
    Mcp,
    /// `safaridriver --bidi <port>`: a WebDriver BiDi automation session.
    Bidi,
    /// Classic WebDriver (`safaridriver -p <port>`).
    WebDriver,
    /// Recognisably a driver, but no automation mode flag was found.
    Unknown,
}

impl AutomationMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "--mcp",
            Self::Bidi => "--bidi",
            Self::WebDriver => "WebDriver",
            Self::Unknown => "unknown mode",
        }
    }

    #[must_use]
    pub fn from_command(command: &str) -> Self {
        let mut arguments = command.split_whitespace().skip(1);
        if arguments.any(|argument| argument == "--mcp") {
            return Self::Mcp;
        }
        let mut arguments = command.split_whitespace().skip(1);
        if arguments.any(|argument| argument == "--bidi") {
            return Self::Bidi;
        }
        if command.split_whitespace().count() > 1 {
            Self::WebDriver
        } else {
            Self::Unknown
        }
    }
}

impl fmt::Display for AutomationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One running automation driver, as read from the process table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutomationDriver {
    pub pid: i32,
    pub mode: AutomationMode,
    pub command: String,
}

impl AutomationDriver {
    /// Compact identity used in typed errors and the daemon shutdown log.
    #[must_use]
    pub fn label(&self) -> String {
        format!("safaridriver {} on pid {}", self.mode, self.pid)
    }

    /// `pid` and the full command line for structured output.
    #[must_use]
    pub fn details(&self) -> [(&'static str, String); 3] {
        [
            ("pid", self.pid.to_string()),
            ("mode", self.mode.as_str().to_owned()),
            ("command", self.command.clone()),
        ]
    }
}

/// Parses `ps -axo pid=,command=` output. Lines that are not a
/// `safaridriver` process are ignored, so the parser is safe against an
/// unrelated process table.
#[must_use]
pub fn parse_process_listing(listing: &str) -> Vec<AutomationDriver> {
    let mut drivers: Vec<AutomationDriver> = listing
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let split = line.find(char::is_whitespace)?;
            let pid: i32 = line[..split].trim().parse().ok()?;
            let command = line[split..].trim();
            let program = command.split_whitespace().next()?;
            let name = Path::new(program).file_name()?.to_str()?;
            (name == SAFARIDRIVER_NAME).then(|| AutomationDriver {
                pid,
                mode: AutomationMode::from_command(command),
                command: command.to_owned(),
            })
        })
        .collect();
    drivers.sort_by_key(|driver| driver.pid);
    drivers
}

/// Which Safari engine the current process table allows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutomationVerdict {
    /// `safari-attach` reads the person's running Safari and needs no
    /// automation slot, so it is usable whenever Safari.app exists.
    pub attach_usable: bool,
    /// `safari-bidi` needs the single automation slot and a driver binary.
    pub bidi_usable: bool,
    /// Human-readable cause when `bidi_usable` is false, empty otherwise.
    pub reason: String,
}

/// Decide which Safari engine is usable from the running drivers. Pure so the
/// doctor verdict and the engine's fail-fast decision share one contract.
#[must_use]
pub fn automation_verdict(
    drivers: &[AutomationDriver],
    driver_installed: bool,
    safari_version: Option<&str>,
) -> AutomationVerdict {
    let Some(_version) = safari_version else {
        return AutomationVerdict {
            attach_usable: false,
            bidi_usable: false,
            reason: "Safari.app was not found".to_owned(),
        };
    };
    if !driver_installed {
        return AutomationVerdict {
            attach_usable: true,
            bidi_usable: false,
            reason: format!("{SAFARIDRIVER_NAME} is missing"),
        };
    }
    match drivers.first() {
        Some(driver) => AutomationVerdict {
            attach_usable: true,
            bidi_usable: false,
            reason: format!(
                "{} already holds Safari's single automation session",
                driver.label()
            ),
        },
        None => AutomationVerdict {
            attach_usable: true,
            bidi_usable: true,
            reason: String::new(),
        },
    }
}

/// Read-only access to the running automation drivers.
pub trait DriverProbe: Send + Sync {
    fn running(&self) -> Result<Vec<AutomationDriver>, String>;
}

/// Reads the process table through `/bin/ps`.
#[derive(Clone, Debug)]
pub struct SystemDriverProbe {
    program: PathBuf,
}

impl Default for SystemDriverProbe {
    fn default() -> Self {
        Self {
            program: PathBuf::from("/bin/ps"),
        }
    }
}

impl SystemDriverProbe {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the `ps` executable for tests or a controlled host.
    #[must_use]
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }
}

impl DriverProbe for SystemDriverProbe {
    fn running(&self) -> Result<Vec<AutomationDriver>, String> {
        let output = Command::new(&self.program)
            .args(["-axo", "pid=,command="])
            .output()
            .map_err(|error| format!("{}: {error}", self.program.display()))?;
        if !output.status.success() {
            return Err(format!(
                "{} exited with {}",
                self.program.display(),
                output.status
            ));
        }
        Ok(parse_process_listing(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }
}

/// The first running driver, if any. Sorted by pid for determinism.
pub fn first_running(probe: &dyn DriverProbe) -> Result<Option<AutomationDriver>, String> {
    Ok(probe.running()?.into_iter().next())
}

/// Version of the installed Safari application, read from its bundle without
/// launching it.
#[must_use]
pub fn installed_safari_version() -> Option<String> {
    for app in [
        "/Applications/Safari.app",
        "/System/Cryptexes/App/System/Applications/Safari.app",
    ] {
        let output = Command::new("/usr/bin/defaults")
            .args([
                "read",
                &format!("{app}/Contents/Info"),
                "CFBundleShortVersionString",
            ])
            .output()
            .ok()?;
        let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if output.status.success() && !version.is_empty() {
            return Some(version);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_keeps_only_driver_processes_and_reports_their_mode() {
        let listing = "\
  100 /usr/bin/safaridriver --mcp
  101 /usr/bin/safaridriver --bidi 8087
  102 /usr/bin/safaridriver -p 4444
  103 /usr/bin/safaridriver
  200 /Applications/Safari.app/Contents/MacOS/Safari
  201 /usr/bin/osascript -e tell application Safari
  202 /tmp/safaridriver-helper --mcp
";
        let drivers = parse_process_listing(listing);
        assert_eq!(
            drivers
                .iter()
                .map(|driver| (driver.pid, driver.mode))
                .collect::<Vec<_>>(),
            [
                (100, AutomationMode::Mcp),
                (101, AutomationMode::Bidi),
                (102, AutomationMode::WebDriver),
                (103, AutomationMode::Unknown),
            ]
        );
        assert_eq!(drivers[0].command, "/usr/bin/safaridriver --mcp");
        assert_eq!(drivers[0].label(), "safaridriver --mcp on pid 100");
    }

    #[test]
    fn listing_without_drivers_is_empty() {
        assert!(parse_process_listing("").is_empty());
        assert!(parse_process_listing("  1 /sbin/launchd\n").is_empty());
        assert!(parse_process_listing("no pid here").is_empty());
    }

    #[test]
    fn verdict_prefers_attach_and_reports_a_busy_bidi_slot() {
        let driver = AutomationDriver {
            pid: 64960,
            mode: AutomationMode::Mcp,
            command: "/usr/bin/safaridriver --mcp".to_owned(),
        };
        let busy = automation_verdict(&[driver], true, Some("27.0"));
        assert!(busy.attach_usable);
        assert!(!busy.bidi_usable);
        assert!(
            busy.reason.contains("safaridriver --mcp on pid 64960"),
            "{busy:?}"
        );

        let free = automation_verdict(&[], true, Some("27.0"));
        assert!(free.attach_usable);
        assert!(free.bidi_usable);
        assert!(free.reason.is_empty());

        let missing_driver = automation_verdict(&[], false, Some("27.0"));
        assert!(missing_driver.attach_usable);
        assert!(!missing_driver.bidi_usable);
        assert!(missing_driver.reason.contains("missing"));

        let missing_safari = automation_verdict(&[], true, None);
        assert!(!missing_safari.attach_usable);
        assert!(!missing_safari.bidi_usable);
    }

    #[test]
    fn probe_uses_the_configured_program() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join(format!(
            "symbrowse-safaridriver-probe-{}",
            std::process::id()
        ));
        let mut file = std::fs::File::create(&path).expect("probe script");
        file.write_all(b"#!/bin/sh\necho '  7 /usr/bin/safaridriver --bidi 8081'\n")
            .expect("write probe script");
        drop(file);
        let mut permissions = std::fs::metadata(&path)
            .expect("probe metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).expect("make probe executable");

        let driver = first_running(&SystemDriverProbe::new().with_program(&path))
            .expect("probe")
            .expect("driver");
        assert_eq!(driver.pid, 7);
        assert_eq!(driver.mode, AutomationMode::Bidi);
        let _ = std::fs::remove_file(path);
    }
}
