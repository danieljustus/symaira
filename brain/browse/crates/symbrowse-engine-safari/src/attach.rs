use std::{
    fmt,
    io::{Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use symbrowse_core::policy::{Allowlist, SsrfGuard};
use symbrowse_engine::capabilities::{Capabilities, capabilities_for};
use symbrowse_engine::{Context, NavigationResult, Page};
use url::Url;

pub const ENGINE_KIND: &str = "safari-attach";
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_NAVIGATION_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
/// Prefix of the per-session marker written to `window.name`. Navigation
/// cannot change `window.name`, so it survives every page load in the tab.
pub const SESSION_MARKER_PREFIX: &str = "symbrowse-session";

/// A prerequisite that must be diagnosed before Safari automation is used.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum SafariPrerequisite {
    ApplicationUnavailable,
    AutomationPermissionDenied,
    WindowUnavailable,
    TabUnavailable,
    DriverUnavailable,
    RemoteAutomationDisabled,
    LoopbackSessionUnavailable,
}

impl fmt::Display for SafariPrerequisite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ApplicationUnavailable => "Safari application unavailable",
            Self::AutomationPermissionDenied => "Safari Automation permission denied",
            Self::WindowUnavailable => "Safari selected window unavailable",
            Self::TabUnavailable => "Safari selected tab unavailable",
            Self::DriverUnavailable => "SafariDriver unavailable",
            Self::RemoteAutomationDisabled => "Safari Remote Automation disabled",
            Self::LoopbackSessionUnavailable => "Safari loopback session unavailable",
        })
    }
}

/// Errors returned by the live-session Apple Events adapter.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum AttachError {
    Closed,
    Prerequisite {
        check: SafariPrerequisite,
        message: String,
    },
    Unsupported {
        operation: String,
    },
    InvalidTarget {
        target: String,
        reason: String,
    },
    Runner {
        message: String,
    },
    TimedOut {
        operation: String,
        timeout: Duration,
    },
    NavigationDidNotSettle {
        target: String,
    },
}

impl fmt::Display for AttachError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("safari attach engine: engine is closed"),
            Self::Prerequisite { check, message } => {
                write!(f, "safari attach prerequisite {check}: {message}")
            }
            Self::Unsupported { operation } => {
                write!(
                    f,
                    "safari attach engine: unsupported operation: {operation}"
                )
            }
            Self::InvalidTarget { target, reason } => {
                write!(
                    f,
                    "safari attach engine: invalid target {target:?}: {reason}"
                )
            }
            Self::Runner { message } => write!(f, "safari engine: osascript failed: {message}"),
            Self::TimedOut { operation, timeout } => {
                write!(f, "safari engine: {operation} timed out after {timeout:?}")
            }
            Self::NavigationDidNotSettle { target } => {
                write!(f, "safari engine: navigation to {target:?} did not settle")
            }
        }
    }
}
impl std::error::Error for AttachError {}

/// The complete side-effect seam for AppleScript execution.
pub trait ScriptRunner: Send + Sync {
    fn run(&self, script: &str, timeout: Duration) -> Result<String, AttachError>;
}

/// Bounded production `osascript` runner that supplies the script on stdin.
#[derive(Clone, Debug)]
pub struct OsascriptRunner {
    program: PathBuf,
    max_output_bytes: usize,
}

impl Default for OsascriptRunner {
    fn default() -> Self {
        Self {
            program: PathBuf::from("osascript"),
            max_output_bytes: 1024 * 1024,
        }
    }
}

impl OsascriptRunner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the executable for an integration test or a controlled host.
    #[must_use]
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }

    /// Bounds stdout retained from the child process.
    #[must_use]
    pub fn with_max_output_bytes(mut self, bytes: usize) -> Self {
        self.max_output_bytes = bytes;
        self
    }
}

impl ScriptRunner for OsascriptRunner {
    fn run(&self, script: &str, timeout: Duration) -> Result<String, AttachError> {
        if script.len() > MAX_SCRIPT_BYTES {
            return Err(AttachError::Runner {
                message: format!("script exceeded {MAX_SCRIPT_BYTES} bytes"),
            });
        }
        let mut command = Command::new(&self.program);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        {
            use std::os::unix::process::CommandExt;
            // The child becomes the process-group leader. This is a safe
            // std::process API and lets timeout cleanup include descendants.
            command.process_group(0);
        }
        let mut child = command.spawn().map_err(|error| AttachError::Runner {
            message: error.to_string(),
        })?;

        let Some(stdout) = child.stdout.take() else {
            terminate_process_group(&mut child);
            return Err(AttachError::Runner {
                message: "osascript stdout pipe was unavailable".to_owned(),
            });
        };
        let max_output_bytes = self.max_output_bytes;
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut output = Vec::new();
            let result = stdout
                .take(max_output_bytes.saturating_add(1) as u64)
                .read_to_end(&mut output);
            let _ = sender.send((output, result));
        });

        let Some(mut stdin) = child.stdin.take() else {
            terminate_process_group(&mut child);
            return Err(AttachError::Runner {
                message: "osascript stdin pipe was unavailable".to_owned(),
            });
        };
        let script = script.as_bytes().to_vec();
        let (write_sender, write_receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let _ = write_sender.send(stdin.write_all(&script));
        });

        use wait_timeout::ChildExt;
        let deadline = Instant::now() + timeout;
        let status = match child.wait_timeout(timeout) {
            Ok(Some(status)) => status,
            Ok(None) => {
                terminate_process_group(&mut child);
                return Err(AttachError::TimedOut {
                    operation: "osascript".to_owned(),
                    timeout,
                });
            }
            Err(error) => {
                terminate_process_group(&mut child);
                return Err(AttachError::Runner {
                    message: error.to_string(),
                });
            }
        };

        match write_receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                terminate_process_group(&mut child);
                return Err(AttachError::Runner {
                    message: error.to_string(),
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                terminate_process_group(&mut child);
                return Err(AttachError::TimedOut {
                    operation: "write osascript input".to_owned(),
                    timeout,
                });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                terminate_process_group(&mut child);
                return Err(AttachError::Runner {
                    message: "stdin writer thread disconnected".to_owned(),
                });
            }
        }

        let (output, read_result) =
            match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // The direct child may have exited while a descendant still
                    // owns stdout. Never join that reader before killing the group.
                    terminate_process_group(&mut child);
                    return Err(AttachError::TimedOut {
                        operation: "read osascript output".to_owned(),
                        timeout,
                    });
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    terminate_process_group(&mut child);
                    return Err(AttachError::Runner {
                        message: "stdout reader thread disconnected".to_owned(),
                    });
                }
            };
        if let Err(error) = read_result {
            terminate_process_group(&mut child);
            return Err(AttachError::Runner {
                message: error.to_string(),
            });
        }
        if output.len() > self.max_output_bytes {
            terminate_process_group(&mut child);
            return Err(AttachError::Runner {
                message: format!("stdout exceeded {} bytes", self.max_output_bytes),
            });
        }
        if !status.success() {
            terminate_process_group(&mut child);
            return Err(AttachError::Runner {
                message: format!("process exited with {status}"),
            });
        }
        Ok(String::from_utf8_lossy(&output).into_owned())
    }
}

fn terminate_process_group(child: &mut Child) {
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        if let Some(pid) = Pid::from_raw(child.id() as i32) {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
    let _ = child.wait();
}

/// URL policy applied before any AppleScript reaches the live Safari tab.
///
/// Both adapters consume the same core policy so an inactive policy permits
/// normal web URLs, while an active allowlist or SSRF guard fails closed.
#[derive(Clone, Debug, Default)]
pub struct NavigationPolicy {
    allowlist: Option<Allowlist>,
    ssrf_guard: Option<SsrfGuard>,
    configuration_error: Option<String>,
}

impl NavigationPolicy {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses the canonical domain allowlist. A malformed configuration is
    /// retained as an error so navigation cannot accidentally proceed.
    #[must_use]
    pub fn from_allowlist(patterns: &[String]) -> Self {
        match Allowlist::parse(patterns) {
            Ok(allowlist) => Self {
                allowlist: Some(allowlist),
                ..Self::default()
            },
            Err(error) => Self {
                configuration_error: Some(error.to_string()),
                ..Self::default()
            },
        }
    }

    #[must_use]
    pub fn with_allowlist(mut self, allowlist: Allowlist) -> Self {
        self.allowlist = Some(allowlist);
        self
    }

    #[must_use]
    pub fn with_ssrf_guard(mut self, guard: SsrfGuard) -> Self {
        self.ssrf_guard = Some(guard);
        self
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.allowlist.as_ref().is_some_and(Allowlist::active)
            || self.ssrf_guard.as_ref().is_some_and(SsrfGuard::enabled)
    }

    pub(crate) fn check(&self, target: &str) -> Result<(), String> {
        if let Some(error) = &self.configuration_error {
            return Err(format!("URL policy is invalid: {error}"));
        }
        if self
            .allowlist
            .as_ref()
            .is_some_and(|allowlist| !allowlist.allows_url(target))
        {
            return Err("blocked by the domain allowlist".to_owned());
        }
        if let Some(guard) = &self.ssrf_guard {
            guard
                .allows_url(target)
                .map_err(|error| format!("blocked by the SSRF guard: {error}"))?;
        }
        Ok(())
    }
}

/// The tab this engine opened for the session. Addressed by a recorded window
/// id plus either the navigation-stable `window.name` marker or, when Apple
/// Events JavaScript is not permitted, the recorded tab index.
#[derive(Clone, Debug, Eq, PartialEq)]
struct TabHandle {
    window_id: i64,
    index: usize,
    marker: Option<String>,
}

impl TabHandle {
    fn reference(&self) -> String {
        format!("tab {} of window id {}", self.index, self.window_id)
    }
}

/// An adapter for the human's already-running Safari session.
pub struct AttachEngine<R = OsascriptRunner> {
    runner: R,
    session_marker: String,
    tab: Mutex<Option<TabHandle>>,
    command_timeout: Duration,
    navigation_timeout: Duration,
    poll_interval: Duration,
    interactions_opt_in: bool,
    navigation_policy: NavigationPolicy,
    closed: bool,
}

impl AttachEngine<OsascriptRunner> {
    #[must_use]
    pub fn default_engine() -> Self {
        Self::new(OsascriptRunner::default())
    }
}

impl<R: ScriptRunner> AttachEngine<R> {
    #[must_use]
    pub fn new(runner: R) -> Self {
        Self {
            runner,
            session_marker: default_session_marker(),
            tab: Mutex::new(None),
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            navigation_timeout: DEFAULT_NAVIGATION_TIMEOUT,
            poll_interval: Duration::from_millis(250),
            interactions_opt_in: false,
            navigation_policy: NavigationPolicy::default(),
            closed: false,
        }
    }

    /// Overrides the per-session tab marker (tests and controlled hosts).
    #[must_use]
    pub fn with_session_marker(mut self, marker: impl Into<String>) -> Self {
        self.session_marker = marker.into();
        self
    }

    #[must_use]
    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    #[must_use]
    pub fn with_navigation_timeout(mut self, timeout: Duration) -> Self {
        self.navigation_timeout = timeout;
        self
    }

    #[must_use]
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    pub fn set_interactions_opt_in(&mut self, enabled: bool) {
        self.interactions_opt_in = enabled;
    }

    #[must_use]
    pub fn with_navigation_policy(mut self, policy: NavigationPolicy) -> Self {
        self.navigation_policy = policy;
        self
    }

    pub fn set_navigation_policy(&mut self, policy: NavigationPolicy) {
        self.navigation_policy = policy;
    }

    /// Verify that Safari answers Apple Events at all. This never enables
    /// Automation or Remote Automation permissions and does not need a tab:
    /// `launch` opens the session's own tab (a window is created when Safari
    /// has none).
    pub fn check_prerequisites(&self) -> Result<(), AttachError> {
        self.ensure_open()?;
        let script = "try\n tell application \"Safari\"\n if not (exists) then return \"application_unavailable\"\n return \"ok\"\n end tell\non error\n return \"automation_permission_denied\"\nend try".to_owned();
        let result = self
            .runner
            .run(&script, self.command_timeout)?
            .trim()
            .to_owned();
        let check = match result.as_str() {
            "ok" => return Ok(()),
            "application_unavailable" => SafariPrerequisite::ApplicationUnavailable,
            _ => SafariPrerequisite::AutomationPermissionDenied,
        };
        Err(AttachError::Prerequisite {
            check,
            message: if result == "ok" {
                String::new()
            } else {
                result
            },
        })
    }

    /// Open the session's own tab. Existing tabs and the front window are
    /// never navigated or reused; the recorded window id and tab index keep
    /// later commands on this tab even after the person switches windows.
    pub fn launch(&self) -> Result<(), AttachError> {
        self.ensure_open()?;
        if self.tab_handle()?.is_some() {
            return Ok(());
        }
        let marker = self.session_marker.clone();
        let script = format!(
            "tell application \"Safari\"\nif (count of windows) = 0 then\nmake new document\nend if\nset target_window to window 1\nset session_tab to make new tab at end of tabs of target_window\nset marker_ok to \"0\"\ntry\ndo JavaScript {marker_script} in session_tab\nset marker_ok to \"1\"\nend try\nreturn ((id of target_window) as text) & \":\" & ((index of session_tab) as text) & \":\" & marker_ok\nend tell",
            marker_script = apple_string(&format!(
                "window.name = {}",
                serde_json::to_string(&marker).unwrap_or_else(|_| "\"\"".to_owned())
            ))
        );
        let answer = self.runner.run(&script, self.command_timeout)?;
        let mut parts = answer.trim().split(':');
        let window_id = parts.next().and_then(|part| part.parse::<i64>().ok());
        let index = parts.next().and_then(|part| part.parse::<usize>().ok());
        let marker_ok = parts.next() == Some("1");
        let (Some(window_id), Some(index)) = (window_id, index) else {
            return Err(AttachError::Prerequisite {
                check: SafariPrerequisite::TabUnavailable,
                message: format!(
                    "Safari did not report the created tab (answer {:?})",
                    answer.trim()
                ),
            });
        };
        self.store_tab(TabHandle {
            window_id,
            index,
            marker: marker_ok.then_some(marker),
        })
    }

    pub fn new_context(&self) -> Result<Context, AttachError> {
        self.ensure_open()?;
        Ok(Context {
            id: ENGINE_KIND.to_owned(),
        })
    }

    pub fn new_page(&self, _context: &Context) -> Result<Page, AttachError> {
        self.ensure_open()?;
        Ok(Page {
            id: "safari-live".to_owned(),
            session_id: String::new(),
        })
    }

    pub fn navigate(&self, _page: &Page, target: &str) -> Result<NavigationResult, AttachError> {
        self.ensure_open()?;
        let target = validate_web_target(target)?;
        if let Err(reason) = self.navigation_policy.check(&target) {
            return Err(AttachError::InvalidTarget { target, reason });
        }
        let reference = self.tab_reference()?;
        // `set URL of tab ...` is the documented Safari navigation property.
        // `set URL of its document` addressed whichever tab Safari considered
        // current, so it could hijack the person's tab.
        let set_url = format!(
            "tell application \"Safari\"\nset URL of {reference} to {}\nend tell",
            apple_string(&target)
        );
        self.runner.run(&set_url, self.command_timeout)?;

        let started = std::time::Instant::now();
        while started.elapsed() < self.navigation_timeout {
            let remaining = self.navigation_timeout.saturating_sub(started.elapsed());
            let command_timeout = self.command_timeout.min(remaining);
            if let Ok(current) = self.current_url_with_timeout(&reference, command_timeout)
                && current == target
            {
                // Match Go's target check: repeated reads can still describe
                // the old page, and a redirect alone does not settle navigation.
                return Ok(NavigationResult {
                    frame_id: "safari-live".to_owned(),
                    loader_id: "safari-live".to_owned(),
                    url: current,
                    error_text: String::new(),
                });
            }
            let sleep_for = self.poll_interval.min(remaining);
            if !sleep_for.is_zero() {
                std::thread::sleep(sleep_for);
            }
        }
        Err(AttachError::NavigationDidNotSettle { target })
    }

    /// Reload the tab, or step through its history, and report the URL the
    /// step settled on.
    ///
    /// `history.back()` returns before Safari commits the traversal, so a URL
    /// read right after it describes the page we just left (#1564). The step
    /// is settled once the tab's committed URL changed; a step with no entry
    /// in that direction cannot change anything and settles after
    /// [`HISTORY_SETTLE_GRACE`]. A reload keeps its URL by definition and
    /// settles on the first committed read.
    ///
    /// The step itself runs `do JavaScript`, so it needs the same explicit
    /// interaction opt-in as any other script-backed operation.
    pub fn navigation(
        &self,
        command: &str,
        timeout: Duration,
    ) -> Result<NavigationResult, AttachError> {
        self.ensure_open()?;
        let step = match command {
            "back" => "history.back()",
            "forward" => "history.forward()",
            "reload" => "location.reload()",
            other => {
                return Err(AttachError::Unsupported {
                    operation: format!("navigation {other:?}"),
                });
            }
        };
        if !self.interactions_opt_in {
            return Err(AttachError::Unsupported {
                operation: format!("{command} (opt-in required)"),
            });
        }
        let started = Instant::now();
        // The URL property needs no Apple Events JavaScript permission, so
        // reading it twice is the evidence that the traversal committed.
        let reference = self.tab_reference()?;
        let before = self.current_url_with_timeout(&reference, remaining(started, timeout))?;
        self.evaluate_raw_with_timeout(step, remaining(started, timeout))?;

        let grace = if command == "reload" {
            Duration::ZERO
        } else {
            HISTORY_SETTLE_GRACE.min(timeout)
        };
        let mut current = before.clone();
        while started.elapsed() < timeout {
            match self.current_url_with_timeout(&reference, remaining(started, timeout)) {
                Ok(url) => {
                    current = url;
                    if current != before || started.elapsed() >= grace {
                        return Ok(history_result(current));
                    }
                }
                // A tab still committing the traversal can answer with a
                // transient runner failure; the deadline decides, not the
                // first read.
                Err(AttachError::TimedOut { .. }) => {}
                Err(error) => return Err(error),
            }
            let sleep_for = self
                .poll_interval
                .min(timeout.saturating_sub(started.elapsed()));
            if !sleep_for.is_zero() {
                std::thread::sleep(sleep_for);
            }
        }
        Ok(history_result(current))
    }

    /// Evaluate fixed inspection expressions without enabling interaction scripts.
    pub fn evaluate(&self, expression: &str) -> Result<serde_json::Value, AttachError> {
        let expression = expression.trim();
        if !matches!(
            expression,
            "document.title" | "location.href" | "window.location.href"
        ) {
            return Err(AttachError::Unsupported {
                operation: "arbitrary evaluation".to_owned(),
            });
        }
        self.evaluate_script(expression)
    }

    /// Evaluate a bounded JSON-producing script after the explicit interaction
    /// opt-in. This is the shared safe seam used for storage and DOM-backed
    /// operations; callers cannot bypass the script-size and lifecycle guards.
    pub fn evaluate_script(&self, expression: &str) -> Result<serde_json::Value, AttachError> {
        self.ensure_open()?;
        if !self.interactions_opt_in {
            return Err(AttachError::Unsupported {
                operation: "evaluation (opt-in required)".to_owned(),
            });
        }
        if expression.len() > MAX_SCRIPT_BYTES {
            return Err(AttachError::Runner {
                message: format!("script exceeded {MAX_SCRIPT_BYTES} bytes"),
            });
        }
        let value = self.evaluate_raw(expression)?;
        let value = value.trim().to_owned();
        Ok(serde_json::from_str(&value).unwrap_or(serde_json::Value::String(value)))
    }

    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        let mut implemented = vec!["InspectionEngine", "NavigationStateProvider"];
        if self.interactions_opt_in && self.navigation_policy.is_active() {
            implemented.push("InteractionEngine");
        }
        let mut result = capabilities_for(ENGINE_KIND, implemented);
        result.launch_mode = "attach".to_owned();
        result
    }

    /// Closing detaches only; the human's Safari process is never touched and
    /// the session tab is left open for the person to read or close.
    pub fn close(&mut self) -> Result<(), AttachError> {
        self.closed = true;
        if let Ok(mut slot) = self.tab.lock() {
            *slot = None;
        }
        Ok(())
    }

    fn ensure_open(&self) -> Result<(), AttachError> {
        if self.closed {
            Err(AttachError::Closed)
        } else {
            Ok(())
        }
    }

    fn tab_handle(&self) -> Result<Option<TabHandle>, AttachError> {
        self.tab
            .lock()
            .map(|handle| handle.clone())
            .map_err(|_| AttachError::Runner {
                message: "session tab lock is poisoned".to_owned(),
            })
    }

    fn store_tab(&self, handle: TabHandle) -> Result<(), AttachError> {
        let mut slot = self.tab.lock().map_err(|_| AttachError::Runner {
            message: "session tab lock is poisoned".to_owned(),
        })?;
        *slot = Some(handle);
        Ok(())
    }

    /// Resolve the session tab. With the `window.name` marker the index is
    /// rescanned on every command, so the person may open or close other tabs
    /// without the engine following them. Without Apple Events JavaScript the
    /// recorded index inside the recorded window is used, which navigation
    /// never changes but another tab insertion can.
    fn tab_reference(&self) -> Result<String, AttachError> {
        let mut handle = self
            .tab_handle()?
            .ok_or_else(|| AttachError::Prerequisite {
                check: SafariPrerequisite::TabUnavailable,
                message: "the session has no Safari tab; launch opens one first".to_owned(),
            })?;
        let Some(marker) = handle.marker.clone() else {
            self.verify_window(&handle)?;
            return Ok(handle.reference());
        };
        let script = format!(
            "tell application \"Safari\"\ntry\nset target_window to window id {window_id}\non error\nreturn \"window_unavailable\"\nend try\nset tab_count to count of tabs of target_window\nrepeat with i from 1 to tab_count\ntry\nif (do JavaScript {name_script} in tab i of target_window) is {marker_literal} then return (i as text)\nend try\nend repeat\nreturn \"0\"\nend tell",
            window_id = handle.window_id,
            name_script = apple_string("window.name"),
            marker_literal = apple_string(&marker)
        );
        let answer = self
            .runner
            .run(&script, self.command_timeout)?
            .trim()
            .to_owned();
        match answer.as_str() {
            "window_unavailable" => Err(AttachError::Prerequisite {
                check: SafariPrerequisite::WindowUnavailable,
                message: format!(
                    "the Safari window {} that holds the session tab was closed",
                    handle.window_id
                ),
            }),
            "0" => Err(AttachError::Prerequisite {
                check: SafariPrerequisite::TabUnavailable,
                message: "the session tab was closed or its marker was cleared".to_owned(),
            }),
            index => {
                let index = index
                    .parse::<usize>()
                    .ok()
                    .filter(|index| *index > 0)
                    .ok_or_else(|| AttachError::Prerequisite {
                        check: SafariPrerequisite::TabUnavailable,
                        message: format!("unexpected Safari tab lookup answer {answer:?}"),
                    })?;
                handle.index = index;
                self.store_tab(handle.clone())?;
                Ok(handle.reference())
            }
        }
    }

    fn verify_window(&self, handle: &TabHandle) -> Result<(), AttachError> {
        let script = format!(
            "tell application \"Safari\"\ntry\nset target_window to window id {}\nreturn ((count of tabs of target_window) as text)\non error\nreturn \"window_unavailable\"\nend try\nend tell",
            handle.window_id
        );
        let answer = self
            .runner
            .run(&script, self.command_timeout)?
            .trim()
            .to_owned();
        if answer == "window_unavailable" {
            return Err(AttachError::Prerequisite {
                check: SafariPrerequisite::WindowUnavailable,
                message: format!(
                    "the Safari window {} that holds the session tab was closed",
                    handle.window_id
                ),
            });
        }
        let count = answer
            .parse::<usize>()
            .map_err(|_| AttachError::Prerequisite {
                check: SafariPrerequisite::TabUnavailable,
                message: format!("unexpected Safari window answer {answer:?}"),
            })?;
        if count < handle.index {
            return Err(AttachError::Prerequisite {
                check: SafariPrerequisite::TabUnavailable,
                message: "the session tab was closed".to_owned(),
            });
        }
        Ok(())
    }

    fn evaluate_raw(&self, expression: &str) -> Result<String, AttachError> {
        self.evaluate_raw_with_timeout(expression, self.command_timeout)
    }

    fn evaluate_raw_with_timeout(
        &self,
        expression: &str,
        timeout: Duration,
    ) -> Result<String, AttachError> {
        let reference = self.tab_reference()?;
        let script = format!(
            "tell application \"Safari\"\ntell {reference}\ndo JavaScript {}\nend tell\nend tell",
            apple_string(expression)
        );
        Ok(self
            .runner
            .run(&script, timeout)?
            .trim_end_matches('\n')
            .to_owned())
    }

    /// Read the tab URL through its Safari property, not `do JavaScript`, so
    /// navigation polling needs no Apple Events JavaScript permission.
    fn current_url_with_timeout(
        &self,
        reference: &str,
        timeout: Duration,
    ) -> Result<String, AttachError> {
        let script = format!(
            "tell application \"Safari\"\ntell {reference}\nreturn URL\nend tell\nend tell"
        );
        let raw = self.runner.run(&script, timeout)?;
        let raw = raw.trim_end_matches('\n');
        Ok(
            serde_json::from_str::<String>(raw)
                .unwrap_or_else(|_| raw.trim_matches('"').to_owned()),
        )
    }
}

/// How long a history step may report an unchanged document before it counts
/// as a no-op (`back` at the first entry, `forward` at the last one).
pub(crate) const HISTORY_SETTLE_GRACE: Duration = Duration::from_millis(500);

fn history_result(url: String) -> NavigationResult {
    NavigationResult {
        frame_id: "safari-live".to_owned(),
        loader_id: "safari-live".to_owned(),
        url,
        error_text: String::new(),
    }
}

/// The operation budget left after `started`, never zero, so a runner is
/// always given a bounded but usable timeout.
fn remaining(started: Instant, timeout: Duration) -> Duration {
    timeout
        .saturating_sub(started.elapsed())
        .max(Duration::from_millis(1))
}

fn validate_web_target(target: &str) -> Result<String, AttachError> {
    let trimmed = target.trim();
    let parsed = Url::parse(trimmed).map_err(|error| AttachError::InvalidTarget {
        target: target.to_owned(),
        reason: error.to_string(),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(AttachError::InvalidTarget {
            target: target.to_owned(),
            reason: "http/https URL required".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

fn apple_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A marker that is unique per engine instance and never derived from the
/// page, so a navigation cannot produce it and another session cannot share it.
fn default_session_marker() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{SESSION_MARKER_PREFIX}-{}-{nanos}", std::process::id())
}
