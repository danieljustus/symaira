//! Write-then-exec fixtures that other threads can race.
//!
//! A test that writes (or copies) an executable and then execs it races every
//! other test thread in the same binary: a thread that forks while the new
//! file's write descriptor is still open leaves its child holding an inherited
//! descriptor of that file, and Linux refuses to exec a file that is open for
//! writing with `ETXTBSY` ("Text file busy",
//! `io::ErrorKind::ExecutableFileBusy`). macOS never reports it, so a local run
//! stays green while Linux CI fails with `fork/exec ...: text file busy`.
//!
//! Two mechanisms close the window; a test binary picks the one its fixture
//! needs (or both):
//!
//! * [`write_lock`] serializes "write an executable" against "fork". Take it
//!   around the write (and around a production call that execs the fixture when
//!   the exec cannot be retried here). Never hold it across [`spawn`],
//!   [`output`] or [`status`]: those take it themselves.
//! * [`spawn`], [`output`] and [`status`] fork under the same lock and retry a
//!   busy exec, for the case where the fixture is exec'd right here.
//!
//! Any other error, and a busy file that stays busy, still fails the test.
//!
//! Each test binary includes this module and uses the entry points it needs, so
//! the others are unused there.
#![allow(dead_code)]

use std::io;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Retries of a busy exec; 50 × 20 ms is far past the fork-to-exec window.
const ATTEMPTS: u32 = 50;
const DELAY: Duration = Duration::from_millis(20);

/// The process-wide write-then-exec lock, shared by every entry point below.
static WRITE_THEN_EXEC: Mutex<()> = Mutex::new(());

/// Serializes a write of an executable against every fork in this test binary.
///
/// Hold it while the executable's write descriptor is open, drop it before
/// waiting on a child.
pub fn write_lock() -> MutexGuard<'static, ()> {
    WRITE_THEN_EXEC
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn retrying<T>(mut attempt: impl FnMut() -> io::Result<T>, action: &str) -> T {
    let mut tries = 0;
    loop {
        match attempt() {
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy && tries < ATTEMPTS => {
                tries += 1;
                std::thread::sleep(DELAY);
            }
            result => return result.unwrap_or_else(|error| panic!("{action}: {error}")),
        }
    }
}

/// [`Command::spawn`] with the fork serialized and the ETXTBSY race retried.
pub fn spawn(command: &mut Command) -> Child {
    let _fork = write_lock();
    retrying(|| command.spawn(), "spawn")
}

/// [`Command::output`] with the fork serialized and the ETXTBSY race retried.
///
/// The child is forked inside the lock; draining its output happens outside it,
/// so a long-running child does not serialize the rest of the binary.
pub fn output(command: &mut Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = spawn(command);
    child
        .wait_with_output()
        .unwrap_or_else(|error| panic!("run: {error}"))
}

/// [`Command::status`] with the fork serialized and the ETXTBSY race retried.
pub fn status(command: &mut Command) -> ExitStatus {
    let mut child = spawn(command);
    child.wait().unwrap_or_else(|error| panic!("run: {error}"))
}

/// The same two entry points as methods, for the many call sites of a test that
/// already builds a `Command` inline.
pub trait LockedCommand {
    fn locked_output(&mut self) -> Output;
    fn locked_status(&mut self) -> ExitStatus;
}

impl LockedCommand for Command {
    fn locked_output(&mut self) -> Output {
        output(self)
    }

    fn locked_status(&mut self) -> ExitStatus {
        status(self)
    }
}
