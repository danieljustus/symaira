#![deny(unsafe_code)]
//! A signal delivered to the accept thread must not stop the daemon.
//!
//! The real daemon reaps guard and key-source children through
//! `wait-timeout`, which installs a `SIGCHLD` handler; `poll(2)` then returns
//! `EINTR` whenever that signal lands on the accept thread (#1545).

mod common;

#[cfg(unix)]
mod unix {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::Path,
        sync::{Arc, mpsc},
        thread,
        time::{Duration, Instant},
    };

    use nix::sys::{
        pthread::{pthread_kill, pthread_self},
        signal::Signal,
    };
    use symbrowse_core::{key_resolver::KeySources, key_sources::SystemKeySources};
    use symbrowse_daemon::{Client, ClientOptions, Frame, Server, ServerOptions};

    #[test]
    fn accept_loop_keeps_serving_when_sigchld_interrupts_poll() {
        // Any bounded child lookup installs the same SIGCHLD handler the
        // guard and key-source lookups install in the real daemon.
        let _ = SystemKeySources::with_programs(
            "/usr/bin/true",
            "/usr/bin/true",
            Duration::from_secs(1),
        )
        .vault("probe");

        // `short_socket_root` keeps `run/default.sock` inside the macOS
        // `SUN_LEN` limit whatever `TMPDIR` the harness supplies (#1565).
        let root = crate::common::short_socket_root("sb-eintr");
        let socket = root.join("run/default.sock");
        let server = Arc::new(
            Server::new(ServerOptions {
                socket_path: socket.clone(),
                session: "default".to_owned(),
                idle_timeout: None,
                state_key_sources: Some(crate::common::isolated_key_sources()),
                ..Default::default()
            })
            .unwrap(),
        );
        let (thread_id, accept_thread) = mpsc::channel();
        let running = server.clone();
        let handle = thread::spawn(move || {
            thread_id.send(pthread_self()).unwrap();
            running.listen_and_serve()
        });
        let accept_thread = accept_thread.recv().unwrap();
        wait_for_socket(&socket);

        // The accept thread sleeps in a 25 ms poll between connections, so a
        // burst of directed signals reliably lands inside that call.
        for _ in 0..200 {
            if handle.is_finished() {
                break;
            }
            pthread_kill(accept_thread, Signal::SIGCHLD).unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !handle.is_finished(),
            "accept loop stopped after a signal: {:?}",
            handle.join().unwrap().err().map(|error| error.to_string())
        );

        let client = Client::new(ClientOptions {
            socket_path: socket.clone(),
            session: "default".to_owned(),
            autostart: false,
            ..Default::default()
        });
        let status = client
            .request_without_autostart(Frame {
                cmd: "daemon.status".to_owned(),
                ..Default::default()
            })
            .unwrap();
        assert!(status.success);
        let stop = client
            .request_without_autostart(Frame {
                cmd: "daemon.stop".to_owned(),
                ..Default::default()
            })
            .unwrap();
        assert!(stop.success);
        assert!(handle.join().unwrap().is_ok());
        let _ = fs::remove_dir_all(root);
    }

    fn wait_for_socket(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if fs::symlink_metadata(path)
                .map(|metadata| metadata.permissions().mode() & 0o777 == 0o600)
                .unwrap_or(false)
            {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("secured socket was not created: {}", path.display());
    }
}
