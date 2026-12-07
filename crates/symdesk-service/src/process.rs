//! Bounded child-process execution shared by the sibling-tool adapters.

use std::{
    io::Read,
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// Extra time to drain output after the deadline or a cancellation killed the
/// child: a killed leader may leave descendants holding the pipes, and Go's
/// `Wait` would block on them forever.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// Extra time to drain output after the child exited on its own. Its pipes are
/// then closed unless a descendant inherited them, so the drain ends as soon as
/// it is scheduled at all. A loaded host can starve that thread for seconds
/// (CI run 46617624102 read an empty Hermes answer after missing the old 2 s
/// bound), so the bound here only covers a leaked descendant, not a slow host.
const EXIT_DRAIN: Duration = Duration::from_secs(60);

/// A finished child. `timed_out` means the deadline killed it.
pub struct Finished {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    /// The caller's cancellation predicate killed it.
    pub cancelled: bool,
    /// The child exited but its output pipes never reached end of file: a
    /// descendant still holds them, so `stdout`/`stderr` are what arrived
    /// before the bound. Callers must report this instead of reading it as an
    /// empty answer.
    pub drain_timed_out: bool,
}

/// Run with stdin closed and stdout/stderr captured separately; kill the
/// child at the deadline. Spawn failures use Go's `fork/exec` wording.
///
/// # Errors
///
/// Returns the spawn failure text.
pub fn run_bounded(command: Command, timeout: Duration) -> Result<Finished, String> {
    run_cancellable(command, timeout, &|| false)
}

/// Like [`run_bounded`], and additionally kill the child as soon as `cancelled`
/// reports true (Go's `exec.CommandContext` on a cancelled context).
///
/// # Errors
///
/// Returns the spawn failure text.
pub fn run_cancellable(
    mut command: Command,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<Finished, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command.spawn().map_err(|error| {
        format!(
            "fork/exec {program}: {}",
            crate::gofmt::os_error_text(&error)
        )
    })?;
    let drain = |mut pipe: Box<dyn Read + Send>| {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
        receiver
    };
    let stdout = drain(Box::new(child.stdout.take().ok_or("stdout pipe")?));
    let stderr = drain(Box::new(child.stderr.take().ok_or("stderr pipe")?));
    let deadline = Instant::now() + timeout;
    let (status, timed_out, was_cancelled) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (status, false, false),
            Ok(None) if cancelled() => {
                let _ = child.kill();
                let status = child.wait().map_err(|error| error.to_string())?;
                break (status, false, true);
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let status = child.wait().map_err(|error| error.to_string())?;
                break (status, true, false);
            }
        }
    };
    // A descendant may keep the pipes open after the child is gone (Go would
    // block on Wait); bound the drain instead of hanging the caller. A child
    // that exited on its own is a different case: nothing should still be
    // writing, so only a genuine leaked descendant runs into the bound.
    let grace = if timed_out || was_cancelled {
        PIPE_GRACE
    } else {
        EXIT_DRAIN
    };
    let mut drain_timed_out = false;
    // The drain thread sends once, at end of file: a bound that expires means
    // nothing arrived, not that a little arrived. Each pipe gets its own bound
    // so a slow stdout drain cannot consume stderr's window.
    let mut collect = |receiver: mpsc::Receiver<Vec<u8>>| match receiver.recv_timeout(grace) {
        Ok(bytes) => bytes,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            drain_timed_out = true;
            Vec::new()
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Vec::new(),
    };
    let stdout = collect(stdout);
    let stderr = collect(stderr);
    Ok(Finished {
        status,
        stdout,
        stderr,
        timed_out,
        cancelled: was_cancelled,
        drain_timed_out,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::{Duration, Instant, run_bounded};
    use std::process::Command;

    /// A child that answers and exits while a descendant it started keeps the
    /// stdout pipe open for longer than the old fixed 2 s drain bound still
    /// yields its answer: the pipe reaches end of file, so the output is not
    /// empty (CI run 46617624102 read it as an empty Hermes answer).
    #[test]
    fn output_waits_for_a_pipe_a_descendant_holds_past_the_kill_grace() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf 'the answer'; sleep 3 &"]);
        let finished = run_bounded(command, Duration::from_secs(30)).expect("the child must start");
        assert!(finished.status.success(), "{:?}", finished.status);
        assert!(!finished.timed_out);
        assert!(!finished.cancelled);
        assert!(!finished.drain_timed_out, "the pipe reached end of file");
        assert_eq!(finished.stdout, b"the answer");
    }

    /// A child the deadline killed is a different case: a descendant may hold
    /// the pipes indefinitely, so the short drain bound still applies and the
    /// caller is told the drain was cut short instead of being handed an empty
    /// answer.
    #[test]
    fn a_killed_child_keeps_the_short_drain_bound() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 5 & wait"]);
        let started = Instant::now();
        let finished =
            run_bounded(command, Duration::from_millis(200)).expect("the child must start");
        assert!(finished.timed_out);
        assert!(
            finished.drain_timed_out,
            "a descendant still holds the pipes after the kill"
        );
        assert_eq!(finished.stdout, b"");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the drain bound must end the call"
        );
    }
}
