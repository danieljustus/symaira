//! Policy gate, out-of-band approval, action journal, flow recorder and the
//! `policy.explain` / `journal.*` / `oob.*` / `handoff` / `flow.record.*`
//! commands of the Go daemon (`cmd/symbrowse/daemon.go` handler switch).

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use symbrowse_core::{
    journal,
    oob::{self, Kind, Status},
    policy::{self as cpolicy, Decision, Mode, Policy, RiskClass},
    policy_guard::{Guard, GuardInput},
};

use crate::{DaemonError, Frame, OperationContext, SessionSpec, codes};

/// Commands the Go handler routes through `DecideAndConfirm` and the journal.
pub(super) const GATED: &[&str] = &[
    "fetch.url",
    "fetch.batch",
    "wayback.snapshots",
    "open",
    "goto",
    "back",
    "forward",
    "reload",
    "wait",
    "snapshot",
    "read",
    "find",
    "a11y",
    "screenshot",
    "click",
    "dblclick",
    "fill",
    "type",
    "press",
    "hover",
    "focus",
    "select",
    "check",
    "uncheck",
    "scroll",
    "scrollintoview",
    "get.text",
    "get.html",
    "get.value",
    "get.attr",
    "get.title",
    "get.url",
    "get.count",
    "get.box",
    "get.styles",
    "is.visible",
    "is.enabled",
    "is.checked",
    "cookies.list",
    "cookies.set",
    "cookies.clear",
    "storage.list",
    "storage.set",
    "storage.clear",
    "set.viewport",
    "set.device",
    "set.geo",
    "set.offline",
    "set.headers",
    "set.media",
    "set.user-agent",
    "eval",
    "console.list",
    "console.clear",
    "errors.list",
    "errors.clear",
    "network.requests",
    "network.request",
    "network.route",
    "network.unroute",
    "network.har",
    "upload",
    "downloads.list",
    "download.setdir",
    // Rust-only command (#1548): a read-only cookie-metadata precheck is
    // journaled so an agent's signed-in decision stays auditable. Its risk
    // class is `read`, so the gate never asks for confirmation.
    "state.check",
];

/// Commands the flow recorder keeps (Go `isRecordableCommand`).
const RECORDABLE: &[&str] = &[
    "open",
    "goto",
    "click",
    "dblclick",
    "fill",
    "type",
    "press",
    "hover",
    "focus",
    "select",
    "check",
    "uncheck",
    "wait",
    "snapshot",
    "scroll",
    "scrollintoview",
];

#[derive(Default)]
struct Recorder {
    active: bool,
    actions: Vec<Value>,
    index: i64,
}

pub(super) struct GoRuntime {
    policy: Policy,
    mode: Mode,
    guard: Option<Guard>,
    pub(super) oob: oob::Manager,
    journal: Option<journal::Store>,
    journal_dir: PathBuf,
    state_dir: PathBuf,
    session: String,
    recorders: Mutex<BTreeMap<String, Recorder>>,
    approval_timeout: Duration,
}

/// How a wait on an out-of-band prompt ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitOutcome {
    /// The human approved it.
    Completed,
    /// The human cancelled it (a denial) or the operation was cancelled.
    Cancelled,
    /// The prompt was still pending when its own or the operation's deadline
    /// expired: nobody approved or denied it in time.
    Pending,
}

pub(super) fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Port of the Go daemon's tolerant `hostOfURL` (not the policy package's).
fn host_of_url(raw: &str) -> String {
    let mut rest = raw;
    let bytes = raw.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'/' {
            rest = raw.get(index + 2..).unwrap_or("");
            break;
        }
    }
    for (index, byte) in rest.as_bytes().iter().enumerate() {
        if *byte == b'/' || *byte == b':' {
            return rest[..index].to_owned();
        }
    }
    rest.to_owned()
}

fn frame_url(frame: &Frame) -> String {
    let Some(args) = frame.args.as_ref().and_then(Value::as_object) else {
        return String::new();
    };
    if let Some(url) = args.get("url").and_then(Value::as_str)
        && !url.is_empty()
    {
        return url.to_owned();
    }
    args.get("urls")
        .and_then(Value::as_array)
        .and_then(|urls| urls.first())
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn failed(message: impl Into<String>) -> DaemonError {
    DaemonError {
        code: codes::OPERATION_FAILED.into(),
        message: message.into(),
        ..Default::default()
    }
}

fn decode_args(frame: &Frame) -> Result<&Value, DaemonError> {
    match frame.args.as_ref() {
        None | Some(Value::Null) => Err(failed("command arguments are required")),
        Some(value) => Ok(value),
    }
}

fn error_kind(error: &DaemonError) -> String {
    if error.code.is_empty() || error.code == codes::OPERATION_FAILED {
        "failed".into()
    } else {
        error.code.clone()
    }
}

/// The one-line out-of-band status text: English, and it names the target the
/// approval is about (the frame's URL, or the session's current page).
pub(super) fn approval_reason(command: &str, class: RiskClass, target: &str) -> String {
    let target = if target.is_empty() {
        "the current session page"
    } else {
        target
    };
    format!("{command} ({class}) requires approval for {target}")
}

/// The typed error for an approval that nobody answered before the deadline.
/// It names the approval id, how to inspect it and how to allow the class.
pub(super) fn approval_timeout_error(
    id: &str,
    command: &str,
    class: RiskClass,
    target: &str,
    policy_path: &str,
    session: &str,
) -> DaemonError {
    let target_text = if target.is_empty() {
        "the current session page"
    } else {
        target
    };
    let host = cpolicy::policy_host(target);
    let domain = if host.is_empty() { "<host>" } else { &host };
    let rule = format!("[[rules]] class = \"{class}\" domain = \"{domain}\" decision = \"allow\"");
    DaemonError {
        code: codes::APPROVAL_TIMEOUT.into(),
        message: format!(
            "approval {id} for {command} ({class}) targeting {target_text} is still pending; the command did not run. Inspect it with `symbrowse oob status --session {session}` or allow the class in {policy_path}: {rule}",
            session = crate::session_quote::quote(session)
        ),
        hint: format!("approve {id} or add the allow rule to {policy_path}, then retry"),
        details: Some(json!({
            "approval_id": id,
            "command": command,
            "class": class.as_str(),
            "target": target,
        })),
        retryable: Some(false),
        requires_user_confirmation: Some(true),
        resume_hint:
            "approve the pending prompt or add an explicit allow rule for the class, then retry"
                .into(),
    }
}

impl GoRuntime {
    pub(super) fn new(spec: &SessionSpec) -> Self {
        let policy_path = spec.state_dir.join("policy.toml");
        let policy = Policy::load(&policy_path).unwrap_or_else(|_| Policy {
            rules: Vec::new(),
            source: policy_path.display().to_string(),
        });
        let mode = if std::env::var("SYMBROWSE_MCP").as_deref() == Ok("1") {
            Mode::Mcp
        } else {
            Mode::Tty
        };
        let journal_dir = spec.state_dir.join("journal");
        let journal = journal::Store::new(
            &journal_dir,
            &spec.session,
            journal::Redactor::standard(),
            String::new(),
        )
        .ok();
        let approval_timeout = std::env::var("SYMBROWSE_APPROVAL_TIMEOUT")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0)
            .map_or(Duration::from_secs(60), Duration::from_secs);
        Self {
            policy,
            mode,
            guard: Guard::detect().filter(Guard::active),
            oob: oob::Manager::new(),
            journal,
            journal_dir,
            state_dir: spec.state_dir.clone(),
            session: spec.session.clone(),
            recorders: Mutex::new(BTreeMap::new()),
            approval_timeout,
        }
    }

    pub(super) fn is_gated(command: &str) -> bool {
        GATED.contains(&command)
    }

    fn decide(
        &self,
        command: &str,
        url: &str,
        mode: Mode,
    ) -> Result<(Decision, &'static str, String), DaemonError> {
        let class = cpolicy::classify(command).map_err(|error| failed(error.to_string()))?;
        let host = host_of_url(url);
        if let Some(guard) = &self.guard {
            return Ok(
                match guard.decide(&GuardInput {
                    command: command.to_owned(),
                    class,
                    domain: host,
                    warnings: Vec::new(),
                }) {
                    Err(error) => (Decision::Deny, "guard", format!("guard failure: {error}")),
                    Ok(outcome) => {
                        let reason = if outcome.reason.is_empty() {
                            "guard".to_owned()
                        } else {
                            format!("guard:{}", outcome.reason)
                        };
                        (outcome.decision, "guard", reason)
                    }
                },
            );
        }
        let (decision, origin) = self.policy.decide(class, &host, mode);
        Ok((decision, "policy", origin))
    }

    /// Resolves the effective policy decision for a gated command.
    pub(super) fn decide_command(
        &self,
        command: &str,
        url: &str,
    ) -> Result<(Decision, &'static str, String), DaemonError> {
        self.decide(command, url, self.mode)
    }

    /// True when the effective decision depends on the target host, so a
    /// caller must resolve the session page before deciding a URL-less command.
    pub(super) fn target_matters(&self, command: &str) -> Result<bool, DaemonError> {
        let class = cpolicy::classify(command).map_err(|error| failed(error.to_string()))?;
        Ok(self.guard.is_some() || self.policy.has_rules_for(class))
    }

    /// Raises the approval prompt for a confirm-gated command and waits for the
    /// human verdict. `Ok(())` means approved; a cancel keeps the typed
    /// `peer_denied` denial, and an unanswered prompt becomes the typed
    /// `approval_timeout` that names it.
    pub(super) async fn await_approval(
        &self,
        command: &str,
        target: &str,
        operation: &OperationContext,
    ) -> Result<(), DaemonError> {
        let class = cpolicy::classify(command).unwrap_or(RiskClass::Interact);
        let prompt = self.oob.create(
            Kind::Approval,
            "Symaira Browse: Freigabe nötig",
            approval_reason(command, class, target),
            self.approval_timeout,
            now_rfc3339(),
        );
        let timeout_error = approval_timeout_error(
            &prompt.id,
            command,
            class,
            target,
            &self.state_dir.join("policy.toml").display().to_string(),
            &self.session,
        );
        // Registered before the wait so the transport names this approval when
        // the operation deadline wins the race against this handler.
        operation.set_pending_approval(timeout_error.clone());
        notify(&prompt);
        match self
            .wait_for(&prompt.id, self.approval_timeout, operation)
            .await
        {
            WaitOutcome::Completed => {
                operation.clear_pending_approval();
                Ok(())
            }
            WaitOutcome::Cancelled => {
                operation.clear_pending_approval();
                Err(Self::gate_denied(command, Decision::Confirm))
            }
            // Keep the transport's copy: it answers with the same error.
            WaitOutcome::Pending => Err(timeout_error),
        }
    }

    /// Wait for a prompt without blocking cancellation: poll the manager so a
    /// cancelled operation stops waiting promptly. An expired window or a
    /// cancelled operation resolves to `Pending` (nobody decided).
    async fn wait_for(
        &self,
        id: &str,
        timeout: Duration,
        operation: &OperationContext,
    ) -> WaitOutcome {
        let started = Instant::now();
        loop {
            let Some(prompt) = self.oob.get(id) else {
                return WaitOutcome::Cancelled;
            };
            match prompt.status {
                Status::Completed => return WaitOutcome::Completed,
                Status::Cancelled => return WaitOutcome::Cancelled,
                Status::Timeout => return WaitOutcome::Pending,
                Status::Pending => {}
            }
            if started.elapsed() >= timeout {
                self.oob.expire(id);
                return WaitOutcome::Pending;
            }
            if operation.is_cancelled() || operation.remaining().is_zero() {
                self.oob.cancel(id, "cancelled");
                return WaitOutcome::Pending;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub(super) fn gate_denied(command: &str, decision: Decision) -> DaemonError {
        DaemonError {
            code: codes::PEER_DENIED.into(),
            message: format!("policy decision {decision} denied {command}"),
            ..Default::default()
        }
    }

    /// Append one journal entry; failures become a response warning message.
    pub(super) fn journal_append(
        &self,
        frame: &Frame,
        decider: &str,
        url_before: String,
        url_after: String,
        duration_ms: u64,
        outcome: &Result<(), DaemonError>,
    ) -> Option<String> {
        let store = self.journal.as_ref()?;
        let entry = journal::Entry {
            timestamp: now_rfc3339(),
            session: frame.session.clone(),
            command: frame.cmd.clone(),
            args: frame.args.clone().filter(|args| !args.is_null()),
            url_before,
            url_after,
            risk_class: cpolicy::class_for_command(&frame.cmd)
                .map_or_else(|| "unknown".to_owned(), |class| class.as_str().to_owned()),
            decider: decider.to_owned(),
            duration_ms: (duration_ms > 0).then_some(duration_ms),
            result: match outcome {
                Ok(()) => "ok".into(),
                Err(error) => format!("error:{}", error_kind(error)),
            },
            ..journal::Entry::default()
        };
        store
            .append(entry)
            .err()
            .map(|error| format!("journal append failed: {error}"))
    }

    pub(super) fn frame_journal_url(frame: &Frame) -> String {
        frame_url(frame)
    }

    // ---- flow.record.* ---------------------------------------------------

    pub(super) fn record_command(&self, frame: &Frame) -> Result<Value, DaemonError> {
        let mut recorders = self
            .recorders
            .lock()
            .map_err(|_| failed("recorder lock poisoned"))?;
        let recorder = recorders.entry(frame.session.clone()).or_default();
        match frame.cmd.as_str() {
            "flow.record.start" => {
                recorder.actions.clear();
                recorder.index = 0;
                recorder.active = true;
                Ok(json!({"recording": true, "session": frame.session}))
            }
            "flow.record.stop" => {
                recorder.active = false;
                Ok(json!({
                    "recording": false,
                    "session": frame.session,
                    "actions": recorder.actions,
                }))
            }
            "flow.record.status" => Ok(json!({
                "recording": recorder.active,
                "session": frame.session,
                "actions": recorder.actions.len(),
            })),
            other => Err(failed(format!("unknown recording command {other:?}"))),
        }
    }

    /// Go `recordFrame`: keep navigation/interaction frames while recording.
    pub(super) fn record_frame(&self, frame: &Frame) {
        if !RECORDABLE.contains(&frame.cmd.as_str()) {
            return;
        }
        let Ok(mut recorders) = self.recorders.lock() else {
            return;
        };
        let Some(recorder) = recorders.get_mut(&frame.session) else {
            return;
        };
        if !recorder.active {
            return;
        }
        let args = frame.args.as_ref().and_then(Value::as_object);
        let text = |key: &str| {
            args.and_then(|args| args.get(key))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let (url, selector, value) = (text("url"), text("selector"), text("value"));
        let (selector, value) = if !url.is_empty() {
            (url, String::new())
        } else if !selector.is_empty() {
            (selector, value)
        } else {
            (String::new(), value)
        };
        let mut action = serde_json::Map::new();
        action.insert("index".into(), json!(recorder.index));
        action.insert("command".into(), json!(frame.cmd));
        if !selector.is_empty() {
            action.insert("selector".into(), json!(selector));
        }
        if !value.is_empty() {
            action.insert("value".into(), json!(value));
        }
        recorder.index += 1;
        recorder.actions.push(Value::Object(action));
    }

    // ---- policy.explain --------------------------------------------------

    pub(super) fn policy_explain(&self, frame: &Frame) -> Result<Value, DaemonError> {
        let args = decode_args(frame)?;
        let text = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let (command, url, mode_text) = (text("command"), text("url"), text("mode"));
        let mode = match mode_text.as_str() {
            "" => self.mode,
            "mcp" => Mode::Mcp,
            _ => Mode::Tty,
        };
        let mut explanation = self
            .policy
            .explain(&command, &url, mode)
            .map_err(|error| failed(error.to_string()))?;
        let (_, decider, reason) = self.decide(&command, &url, mode)?;
        let guard = self
            .guard
            .as_ref()
            .map_or_else(|| "not configured".to_owned(), Guard::command);
        explanation.push_str(&format!(
            "\ndecider:   {decider}\nguard:     {guard}\nreason:    {reason}"
        ));
        Ok(json!({
            "explanation": explanation,
            "source": self.policy.source,
            "decider": decider,
            "guard_active": self.guard.is_some(),
        }))
    }

    // ---- journal.* ---------------------------------------------------------

    pub(super) fn journal_command(&self, frame: &Frame) -> Result<Value, DaemonError> {
        let store = self
            .journal
            .as_ref()
            .ok_or_else(|| failed("journal is not enabled"))?;
        let args = frame.args.as_ref().and_then(Value::as_object);
        let requested = args
            .and_then(|args| args.get("session"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (store, session) = if requested.is_empty() {
            (store.clone(), frame_session(store, &self.journal_dir))
        } else {
            let reopened = journal::Store::new(
                &self.journal_dir,
                requested,
                journal::Redactor::standard(),
                String::new(),
            )
            .map_err(|error| failed(error.to_string()))?;
            (reopened, requested.to_owned())
        };
        let entries = match frame.cmd.as_str() {
            "journal.tail" => {
                let lines = args
                    .and_then(|args| args.get("lines"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                store.tail(lines)
            }
            _ => store.read(),
        }
        .map_err(|error| failed(error.to_string()))?;
        Ok(json!({
            "schema_version": journal::SCHEMA_VERSION,
            "session": session,
            "entries": if entries.is_empty() { Value::Null } else { json!(entries) },
        }))
    }

    // ---- oob.* / handoff ---------------------------------------------------

    pub(super) fn oob_command(&self, frame: &Frame) -> Result<Value, DaemonError> {
        match frame.cmd.as_str() {
            "oob.status" => {
                let active = self.oob.active();
                Ok(match active {
                    Some(prompt) => json!({"active": true, "prompt": prompt_json(&prompt)}),
                    None => json!({"active": false}),
                })
            }
            "oob.complete" => {
                let id = string_arg(decode_args(frame)?, "id");
                self.finish_prompt(&id, |manager, id| manager.complete(id, None))
            }
            "oob.cancel" => {
                let args = decode_args(frame)?;
                let (id, reason) = (string_arg(args, "id"), string_arg(args, "reason"));
                self.finish_prompt(&id, |manager, id| manager.cancel(id, reason.clone()))
            }
            other => Err(failed(format!("unknown oob command {other:?}"))),
        }
    }

    fn finish_prompt(
        &self,
        id: &str,
        finish: impl Fn(&oob::Manager, &str) -> Option<oob::Prompt>,
    ) -> Result<Value, DaemonError> {
        let Some(existing) = self.oob.get(id) else {
            return Err(failed(format!("oob prompt {id:?} not found")));
        };
        match finish(&self.oob, id) {
            Some(prompt) => Ok(prompt_json(&prompt)),
            None => Err(failed(format!(
                "oob prompt {id:?} is already {}",
                status_name(existing.status)
            ))),
        }
    }

    pub(super) async fn handoff(
        &self,
        frame: &Frame,
        operation: &OperationContext,
    ) -> Result<Value, DaemonError> {
        let args = decode_args(frame)?;
        let reason = string_arg(args, "reason");
        let timeout_text = string_arg(args, "timeout");
        let timeout = if timeout_text.is_empty() {
            Duration::from_secs(300)
        } else {
            parse_go_duration(&timeout_text)
                .ok_or_else(|| failed(format!("invalid timeout {timeout_text:?}")))?
        };
        let prompt = self.oob.create(
            Kind::Handoff,
            "Symaira Browse: der Agent wartet",
            reason,
            timeout,
            now_rfc3339(),
        );
        notify(&prompt);
        let started = Instant::now();
        let outcome = self.wait_for(&prompt.id, timeout, operation).await;
        let finished = self.oob.get(&prompt.id);
        let mut payload = serde_json::Map::new();
        payload.insert(
            "status".into(),
            json!(match outcome {
                WaitOutcome::Completed => "completed",
                WaitOutcome::Cancelled => "cancelled",
                WaitOutcome::Pending => "timeout",
            }),
        );
        payload.insert("prompt_id".into(), json!(prompt.id));
        payload.insert(
            "duration_ms".into(),
            json!(started.elapsed().as_millis() as u64),
        );
        if let Some(Value::Object(result)) = finished.and_then(|prompt| prompt.result) {
            for (key, value) in result {
                payload.insert(key, value);
            }
        }
        if outcome == WaitOutcome::Pending {
            return Err(DaemonError {
                code: codes::HANDOFF_TIMEOUT.into(),
                message: format!(
                    "handoff timed out for session {}",
                    crate::session_quote::quote(&frame.session)
                ),
                ..Default::default()
            });
        }
        Ok(Value::Object(payload))
    }
}

/// The Go `oob.Prompt` wire shape (`timeout` in nanoseconds, optional result).
fn prompt_json(prompt: &oob::Prompt) -> Value {
    let mut value = json!({
        "id": prompt.id,
        "kind": prompt.kind,
        "title": prompt.title,
        "reason": prompt.reason,
        "status": prompt.status,
        "created_at": prompt.created_at,
    });
    if prompt.timeout_ms > 0 {
        value["timeout"] = json!(prompt.timeout_ms.saturating_mul(1_000_000));
    }
    if let Some(result) = &prompt.result {
        value["result"] = result.clone();
    }
    value
}

fn frame_session(store: &journal::Store, _dir: &std::path::Path) -> String {
    store
        .path()
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn string_arg(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Pending => "pending",
        Status::Completed => "completed",
        Status::Cancelled => "cancelled",
        Status::Timeout => "timeout",
    }
}

/// Minimal `time.ParseDuration`: sequences of `<number><unit>` with
/// ns, us, µs, ms, s, m, h units.
pub(super) fn parse_go_duration(text: &str) -> Option<Duration> {
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total = 0f64;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let number: f64 = rest[..end].parse().ok()?;
        rest = &rest[end..];
        let unit_end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let scale = match &rest[..unit_end] {
            "ns" => 1e-9,
            "us" | "µs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        total += number * scale;
        rest = &rest[unit_end..];
    }
    Some(Duration::from_secs_f64(total))
}

/// Fire-and-forget platform notification (macOS `osascript`). Failures never
/// block the prompt. `SYMBROWSE_OOB_NOTIFY=off` disables it for tests.
fn notify(prompt: &oob::Prompt) {
    if !cfg!(target_os = "macos") || std::env::var("SYMBROWSE_OOB_NOTIFY").as_deref() == Ok("off") {
        return;
    }
    let command = oob::notification_command(prompt);
    std::thread::spawn(move || {
        let _ = std::process::Command::new(&command.program)
            .args(&command.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_line_is_english_and_names_the_target() {
        let line = approval_reason("eval", RiskClass::Eval, "https://example.com/a");
        assert_eq!(
            line,
            "eval (eval) requires approval for https://example.com/a"
        );
        assert!(!line.contains("gegen"));
        assert_eq!(
            approval_reason("eval", RiskClass::Eval, ""),
            "eval (eval) requires approval for the current session page"
        );
    }

    #[test]
    fn timeout_error_names_the_approval_and_how_to_allow_it() {
        let error = approval_timeout_error(
            "oob-4",
            "eval",
            RiskClass::Eval,
            "https://example.com/a",
            "/state/policy.toml",
            "default",
        );
        assert_eq!(error.code, codes::APPROVAL_TIMEOUT);
        for needle in [
            "oob-4",
            "symbrowse oob status --session \"default\"",
            "/state/policy.toml",
            "class = \"eval\"",
            "domain = \"example.com\"",
            "decision = \"allow\"",
        ] {
            assert!(
                error.message.contains(needle),
                "message misses {needle:?}: {}",
                error.message
            );
        }
        assert_eq!(error.retryable, Some(false));
        assert_eq!(error.requires_user_confirmation, Some(true));
        assert!(!error.resume_hint.is_empty());
        let details = error.details.expect("details");
        assert_eq!(details["approval_id"], "oob-4");
        assert_eq!(details["class"], "eval");
    }

    #[test]
    fn timeout_error_without_a_target_still_explains_the_rule() {
        let error = approval_timeout_error(
            "oob-1",
            "eval",
            RiskClass::Eval,
            "",
            "/s/policy.toml",
            "default",
        );
        assert!(error.message.contains("the current session page"));
        assert!(error.message.contains("domain = \"<host>\""));
    }
}
