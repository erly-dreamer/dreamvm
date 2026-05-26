//! Per-port state: child process + I/O handles + owner tracking.
//!
//! ## Port lifecycle
//!
//! A port is opened by `open_port/2` and closed by:
//! - An explicit `port_close/1` from Erlang code.
//! - The OS child process exiting (the stdout reader task detects EOF).
//! - The owner process exiting (the scheduler calls
//!   `PortTable::close_ports_for_owner`).
//!
//! When a port closes it delivers `{Port, closed}` to the owner mailbox
//! (OTP `erts/emulator/beam/io.c` -- `deliver_read_message` EOF path).
//!
//! ## Stdin writes
//!
//! `port_command/2` writes Data (binary or iolist flattened to bytes) to
//! the child's stdin pipe.  At v0.3 this is a synchronous `tokio::task::block_in_place`
//! call on the `ChildStdin` handle.  A full async write path defers to v0.4
//! (multi-pool scheduler).
//!
//! ## Stdout reading
//!
//! A dedicated tokio task reads stdout in a loop and sends messages through
//! an `mpsc::Sender<PortMessage>` channel.  The scheduler (or the BIF call
//! site that created the port) polls this channel to drain pending messages
//! into the owner mailbox.
//!
//! ## OTP citations
//!
//! - Message shapes: `erts/emulator/beam/io.c` `deliver_read_message`
//!   (data: `{Port, {data, Bytes}}`; eof: `{Port, eof}`;
//!   exit_status: `{Port, {exit_status, N}}`).
//! - Port close notification: `{Port, closed}` -- `erl_port.c`
//!   `erts_port_command` / `close_port` paths.

use std::process::Stdio;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::mpsc;

use erly_symbols::Port as ErlPort;

// ---------------------------------------------------------------------------
// PortConfig
// ---------------------------------------------------------------------------

/// Configuration for a new port, built by `open_port/2`.
///
/// At v0.3 only `{spawn, Cmd}` and `{spawn_executable, Path}` are supported.
/// The `args`, `cd`, `binary`, `eof`, and `exit_status` options are the
/// complete option set at v0.3; further options (`{packet, N}`,
/// `{connect, Pid}`) defer to v0.4.
///
/// OTP: `erlang:open_port(PortName, PortSettings)` --
/// `erts/preloaded/src/erlang.erl` line 7960.
#[derive(Debug, Clone)]
pub struct PortConfig {
    /// Path to the executable (from `{spawn_executable, Path}` or the
    /// argv[0] extracted from `{spawn, Cmd}`).
    pub program: String,

    /// Argument list for the executable.  Empty when `{spawn, Cmd}` is used
    /// without explicit `{args, [...]}` (the shell-split args are in `program`
    /// for the `{spawn, Cmd}` case).
    pub args: Vec<String>,

    /// Working directory override (`{cd, Dir}`).  `None` = inherit.
    pub cd: Option<String>,

    /// `true` when the `binary` option was passed (`{mode, binary}`).
    /// At v0.3 all data is delivered as `Repr::Binary`; this flag is
    /// recorded for future line-mode deferral.
    pub binary_mode: bool,

    /// `true` when the `eof` option was passed.
    ///
    /// OTP: when `eof` is set, the port is not closed at EOF and a
    /// `{Port, eof}` message is sent to the owner instead of an exit signal
    /// (`erts/preloaded/src/erlang.erl` line 7960, `eof` option docs).
    /// When `false` (the default), EOF closes the port and sends an exit
    /// signal to the owner (scheduler wiring for the exit-signal path defers
    /// to G1; see BEAM-compat deviation note in the scope doc).
    pub eof: bool,

    /// `true` when the `exit_status` option was passed.
    ///
    /// OTP: when `exit_status` is set, a `{Port, {exit_status, N}}` message
    /// is sent to the owner when the child process exits
    /// (`erts/preloaded/src/erlang.erl` line 7960, `exit_status` option docs).
    /// When `false` (the default), no exit-status message is delivered.
    pub exit_status: bool,
}

// ---------------------------------------------------------------------------
// PortMessage
// ---------------------------------------------------------------------------

/// A message produced by the stdout-reader tokio task, to be deposited in
/// the owner process mailbox by the scheduler or poll site.
///
/// OTP message shapes (all cite `erts/emulator/beam/io.c`):
/// - `{Port, {data, Bytes}}` -- stdout data arrived.
/// - `{Port, eof}` -- stdout reached EOF (child closed its write end).
/// - `{Port, {exit_status, N}}` -- child exited with status `N`.
/// - `{Port, closed}` -- port was closed (by owner or by child exit).
#[derive(Debug, Clone)]
pub enum PortMessage {
    /// Stdout data arrived from the child.
    Data(Vec<u8>),
    /// Child stdout closed (EOF on the pipe).
    Eof,
    /// Child exited with the given status code.
    ExitStatus(i32),
    /// Port was closed (port_close/1 or owner exit).
    Closed,
}

// ---------------------------------------------------------------------------
// Port
// ---------------------------------------------------------------------------

/// State for a single open port.
///
/// Holds the `tokio::process::Child` handle (for OS process management),
/// the stdin `ChildStdin` write handle (for `port_command/2`), and the
/// `mpsc::Receiver` channel from the stdout-reader tokio task.
///
/// The child is stored as `Option<Child>` so we can call `child.wait()` or
/// `child.kill()` at close time without a full move.
pub struct Port {
    /// The canonical port identifier (wraps `erly_symbols::Port`, ADR 0004).
    pub id: ErlPort,

    /// The owner process's PID (as a raw `u64` from `erly_symbols::Pid`).
    /// Used by `close_ports_for_owner` to find all ports belonging to an
    /// exiting process.
    pub owner_id: u64,

    /// The program name / path (for `port_info(name)`).
    pub name: String,

    /// The OS PID of the child process (for `port_info(os_pid)`).
    pub os_pid: Option<u32>,

    /// Stdin write handle.  `None` after the port is closed.
    pub stdin: Option<ChildStdin>,

    /// Pending messages from the stdout-reader task.
    pub messages: mpsc::Receiver<PortMessage>,

    /// The child process handle.  `None` after `close()` has been called.
    pub child: Option<Child>,

    /// Whether the port has been marked as closed (eof or explicit close).
    pub closed: bool,
}

impl Port {
    /// Spawn a child process and return a [`Port`] + the background reader task
    /// via the message channel.
    ///
    /// Spawning is synchronous from the caller's perspective: `tokio::process::Command`
    /// is used inside the tokio runtime context provided by `handle`.
    ///
    /// The stdout-reader task is spawned on `handle`; it exits when the child
    /// closes its stdout.
    ///
    /// OTP: `open_port({spawn_executable, Path}, Opts)` --
    /// `erts/preloaded/src/erlang.erl` line 7960;
    /// `erts/emulator/beam/io.c` `open_driver`.
    pub fn spawn(
        config: &PortConfig,
        id: ErlPort,
        owner_id: u64,
        handle: &tokio::runtime::Handle,
    ) -> Result<Self, std::io::Error> {
        use tokio::process::Command;

        // Build the tokio command.
        let mut cmd = Command::new(&config.program);
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit()) // inherit stderr so port errors surface naturally
            .kill_on_drop(true); // prevent child leak on Port drop or panic unwind

        if let Some(cd) = &config.cd {
            cmd.current_dir(cd);
        }

        // Spawn the child within the provided runtime context.
        let mut child = handle.block_on(async { cmd.spawn() })?;

        let os_pid = child.id();
        let stdin = child.stdin.take();
        let stdout: Option<ChildStdout> = child.stdout.take();

        // Create channel for messages from the reader task.
        let (tx, rx) = mpsc::channel::<PortMessage>(64);

        // Spawn the stdout-reader task.
        //
        // The task:
        // 1. Reads stdout into Data messages until EOF.
        // 2. After EOF, awaits child.wait() and conditionally emits ExitStatus
        //    (only when the `exit_status` open_port option was set).
        // 3. Conditionally emits Eof (only when the `eof` open_port option was
        //    set; otherwise the port-exit-signal path applies -- scheduler
        //    wiring defers to G1, see scope doc BEAM-compat deviation).
        //
        // OTP: `erts/emulator/beam/io.c` `deliver_read_message` line 3353.
        if let Some(mut stdout) = stdout {
            let want_eof = config.eof;
            let want_exit_status = config.exit_status;
            // child is taken from self.child for the reader task so it can
            // await wait().  Port::close() handles the case where child is
            // already None (taken by the reader task after natural exit).
            // We move the child into the task; self.child is set to None here.
            let mut child_for_task = child;
            handle.spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) => {
                            // EOF: child closed its stdout write end.
                            break;
                        }
                        Ok(n) => {
                            let data = buf[..n].to_vec();
                            if tx.send(PortMessage::Data(data)).await.is_err() {
                                // Receiver dropped (port closed).
                                return;
                            }
                        }
                        Err(_) => {
                            // Read error -- treat as EOF.
                            break;
                        }
                    }
                }
                // Stdout is at EOF.  Reap the child to capture exit status and
                // avoid zombies, regardless of options.
                let exit_code = match child_for_task.wait().await {
                    Ok(status) => status.code().unwrap_or(-1),
                    Err(_) => -1,
                };
                if want_exit_status {
                    let _ = tx.send(PortMessage::ExitStatus(exit_code)).await;
                }
                if want_eof {
                    let _ = tx.send(PortMessage::Eof).await;
                }
                // If neither option is set: no message is emitted here.  The
                // port-exit-signal to the owner is the correct OTP behaviour
                // (scheduler wiring defers to G1; see scope doc).
            });

            return Ok(Self {
                id,
                owner_id,
                name: config.program.clone(),
                os_pid,
                stdin,
                messages: rx,
                child: None, // child moved into reader task
                closed: false,
            });
        }

        Ok(Self {
            id,
            owner_id,
            name: config.program.clone(),
            os_pid,
            stdin,
            messages: rx,
            child: Some(child),
            closed: false,
        })
    }

    /// Write bytes to the child's stdin.
    ///
    /// Returns `Ok(())` on success or `Err(io::Error)` if the write fails
    /// (child exited / pipe broken).  The caller converts an `Err` to a
    /// `badarg` exception per OTP semantics for `port_command/2`.
    ///
    /// At v0.3 this is a synchronous write using the provided tokio handle.
    ///
    /// OTP: `port_command(Port, Data)` -- `erl_port.c` `erts_port_command`.
    pub fn write(&mut self, data: &[u8], handle: &tokio::runtime::Handle) -> std::io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "port stdin is closed")
        })?;
        handle.block_on(async { stdin.write_all(data).await })
    }

    /// Close the port: kill the child (if still running), close stdin, and
    /// mark the port as closed.
    ///
    /// Does NOT deliver the `{Port, closed}` mailbox message -- that is the
    /// caller's responsibility after this function returns, using the port's
    /// `id` and `owner_id`.
    ///
    /// OTP: `port_close/1` -- `erl_port.c` `close_port`.
    pub fn close(&mut self, handle: &tokio::runtime::Handle) {
        self.closed = true;
        // Drop stdin to close the write end of the pipe.
        self.stdin.take();
        // Kill and wait for the child to avoid zombie processes.
        if let Some(mut child) = self.child.take() {
            let _ = handle.block_on(async {
                let _ = child.kill().await;
                child.wait().await
            });
        }
    }

    /// Drain any pending messages from the stdout-reader task without blocking.
    ///
    /// Returns a `Vec<PortMessage>` of all messages that are currently in the
    /// channel buffer.  The caller converts these to mailbox terms and deposits
    /// them in the owner's mailbox.
    ///
    /// Uses `try_recv` so it never blocks -- this is safe to call from the
    /// single-threaded v0.3 scheduler loop.
    pub fn drain_messages(&mut self) -> Vec<PortMessage> {
        let mut out = Vec::new();
        while let Ok(msg) = self.messages.try_recv() {
            out.push(msg);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn local_handle() -> tokio::runtime::Handle {
        // Create a single-threaded runtime for tests.
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"));
        rt.handle().clone()
    }

    fn make_port_id(n: u64) -> ErlPort {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
        ErlPort::new(node, n, 0)
    }

    #[test]
    fn spawn_echo_and_drain_data() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hello".to_string()],
            cd: None,
            binary_mode: true,
            eof: false,
            exit_status: false,
        };
        let id = make_port_id(1);
        let mut port = Port::spawn(&cfg, id, 0, &handle).expect("spawn /bin/echo must succeed");

        // Give the reader task time to receive output.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(100)).await });

        let msgs = port.drain_messages();
        assert!(
            !msgs.is_empty(),
            "/bin/echo must produce at least one message"
        );
        // First message must be Data with "hello\n".
        let first_data = msgs.iter().find_map(|m| {
            if let PortMessage::Data(b) = m {
                Some(b.clone())
            } else {
                None
            }
        });
        assert!(
            first_data.is_some(),
            "first message from /bin/echo must be Data"
        );
        assert_eq!(
            first_data.unwrap(),
            b"hello\n",
            "/bin/echo hello must output 'hello\\n'"
        );

        port.close(&handle);
    }

    #[test]
    fn spawn_cat_write_and_read_back() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/cat".to_string(),
            args: vec![],
            cd: None,
            binary_mode: true,
            eof: false,
            exit_status: false,
        };
        let id = make_port_id(2);
        let mut port = Port::spawn(&cfg, id, 0, &handle).expect("spawn /bin/cat must succeed");

        // Write a line to cat's stdin.
        port.write(b"ping\n", &handle).expect("write must succeed");

        // Give the reader task time to echo the output.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(100)).await });

        let msgs = port.drain_messages();
        let data = msgs.iter().find_map(|m| {
            if let PortMessage::Data(b) = m {
                Some(b.clone())
            } else {
                None
            }
        });
        assert_eq!(
            data.expect("/bin/cat must echo input back"),
            b"ping\n",
            "/bin/cat must echo stdin to stdout"
        );

        port.close(&handle);
    }

    #[test]
    fn close_marks_port_closed() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/cat".to_string(),
            args: vec![],
            cd: None,
            binary_mode: true,
            eof: false,
            exit_status: false,
        };
        let id = make_port_id(3);
        let mut port = Port::spawn(&cfg, id, 0, &handle).expect("spawn /bin/cat must succeed");
        assert!(!port.closed);
        port.close(&handle);
        assert!(port.closed);
    }

    #[test]
    fn exit_status_emitted_when_option_set() {
        // /bin/true exits with status 0; /bin/false exits with status 1.
        // Verify that ExitStatus(0) arrives when exit_status: true.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/true".to_string(),
            args: vec![],
            cd: None,
            binary_mode: true,
            eof: false,
            exit_status: true,
        };
        let id = make_port_id(4);
        let mut port = Port::spawn(&cfg, id, 0, &handle).expect("spawn /bin/true must succeed");

        // Give the reader task time to reap the child and emit ExitStatus.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        let exit_msg = msgs.iter().find_map(|m| {
            if let PortMessage::ExitStatus(code) = m {
                Some(*code)
            } else {
                None
            }
        });
        assert!(
            exit_msg.is_some(),
            "/bin/true with exit_status:true must deliver ExitStatus message"
        );
        assert_eq!(exit_msg.unwrap(), 0, "/bin/true must exit with status 0");
    }

    #[test]
    fn no_exit_status_without_option() {
        // Without exit_status: true, no ExitStatus message is emitted.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/true".to_string(),
            args: vec![],
            cd: None,
            binary_mode: true,
            eof: false,
            exit_status: false,
        };
        let id = make_port_id(5);
        let mut port = Port::spawn(&cfg, id, 0, &handle).expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        let has_exit = msgs.iter().any(|m| matches!(m, PortMessage::ExitStatus(_)));
        assert!(
            !has_exit,
            "without exit_status option, no ExitStatus message must be emitted"
        );
    }
}
