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
//! the child's stdin pipe.  The write is driven via `trap_io`: when called
//! from a scheduler slot (`async_bif::current_pid()` is set), the write is
//! scheduled as a tokio task and the caller process is parked until it
//! completes.  When called off-slot (unit tests), `trap_io` falls back to
//! a synchronous `block_on`.
//!
//! OTP: `erts_port_command` drives the write asynchronously via the
//! port-driver I/O infrastructure (`erts/emulator/beam/erl_port.c`); the
//! BEAM process is suspended until the command is accepted.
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
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_error::{BifReturn, Exception};
use dreamvm_process::ExitReason;
use dreamvm_term::Term;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};

use erly_symbols::{Pid as ErlPid, Port as ErlPort};

// ---------------------------------------------------------------------------
// PacketMode
// ---------------------------------------------------------------------------

/// Packet framing mode for a port's stdout stream.
///
/// OTP: `{packet, N}` open_port option.
/// Reference: `erts/preloaded/src/erlang.erl` line 7960;
/// `erts/emulator/beam/io.c` `send_msg` packet-mode path.
///
/// The framer is applied at read time in the stdout-reader tokio task:
/// - `Raw`: no framing -- data is forwarded as it arrives.
/// - `N1` / `N2` / `N4`: big-endian length prefix of 1/2/4 bytes
///   followed by exactly that many data bytes.  Each framed unit
///   is delivered as a single `PortMessage::Data`.
/// - `Line`: deliver complete newline-terminated lines (newline excluded
///   from the delivered bytes, matching OTP's `line` mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PacketMode {
    /// No framing. Pass data through as it arrives (default).
    #[default]
    Raw,
    /// 1-byte big-endian length prefix.
    N1,
    /// 2-byte big-endian length prefix.
    N2,
    /// 4-byte big-endian length prefix.
    N4,
    /// Line mode: deliver one complete line per `PortMessage::Data`.
    ///
    /// The newline character is stripped before delivery, matching OTP's
    /// `{packet, line}` behaviour.
    Line,
}

// ---------------------------------------------------------------------------
// PortConfig
// ---------------------------------------------------------------------------

/// Configuration for a new port, built by `open_port/2`.
///
/// OTP: `erlang:open_port(PortName, PortSettings)` --
/// `erts/preloaded/src/erlang.erl` line 7960.
///
/// Derives `Default` so that construction sites can use struct-update syntax
/// (`PortConfig { program, args, ..Default::default() }`) and remain stable
/// when new fields are added.  The derived defaults match BEAM's documented
/// defaults: no `cd`, byte-stream mode (`binary_mode: false`), `eof: false`,
/// `exit_status: false`, `PacketMode::Raw`, no env overrides, and
/// `stderr_to_stdout: false`.
#[derive(Debug, Clone, Default)]
pub struct PortConfig {
    /// Path to the executable.
    ///
    /// For `{spawn, Cmd}` this is `/bin/sh`; `args` will be `["-c", Cmd]`.
    /// For `{spawn_executable, Path}` this is the exact path.
    pub program: String,

    /// Argument list for the executable.
    ///
    /// For `{spawn, Cmd}` this is `["-c", Cmd]`.
    /// For `{spawn_executable, Path}` this comes from the `{args, [...]}` option.
    pub args: Vec<String>,

    /// Working directory override (`{cd, Dir}`).  `None` = inherit.
    pub cd: Option<String>,

    /// `true` when the `binary` option was passed (`{mode, binary}`).
    ///
    /// When `false`, stdout/stderr data is delivered as a proper byte list.
    /// When `true`, data is delivered as a binary.
    pub binary_mode: bool,

    /// `true` when the `eof` option was passed.
    ///
    /// OTP: when `eof` is set, the port is not closed at EOF and a
    /// `{Port, eof}` message is sent to the owner instead of an exit signal
    /// (`erts/preloaded/src/erlang.erl` line 7960, `eof` option docs).
    /// When `false` (the default), EOF closes the port and sends a port-exit
    /// signal (`{'EXIT', Port, normal}` to a trapping owner) to the owner --
    /// wired through `PortMessage::Exit` and the scheduler's
    /// `deliver_port_exit_signal`.
    pub eof: bool,

    /// `true` when the `exit_status` option was passed.
    ///
    /// OTP: when `exit_status` is set, a `{Port, {exit_status, N}}` message
    /// is sent to the owner when the child process exits
    /// (`erts/preloaded/src/erlang.erl` line 7960, `exit_status` option docs).
    /// When `false` (the default), no exit-status message is delivered.
    pub exit_status: bool,

    /// Packet framing mode (`{packet, N}` option).  Default is `Raw`.
    ///
    /// OTP: `erts/emulator/beam/io.c` packet-mode read path.
    pub packet: PacketMode,

    /// Environment variables to set or remove in the child process.
    ///
    /// Each entry is `(key, Some(value))` to set, or `(key, None)` to remove
    /// the variable from the inherited environment.
    ///
    /// OTP: `{env, [{Key, Val | false}]}` open_port option --
    /// `erts/preloaded/src/erlang.erl` line 7960 `env` option;
    /// `erts/emulator/sys/unix/sys_drivers.c` `open_driver` env-handling path.
    pub env: Vec<(String, Option<String>)>,

    /// `true` when the `stderr_to_stdout` option was passed: the child's
    /// stderr is merged into the same pipe as stdout (so port owners receive
    /// stderr output as port data on the stdout channel).
    ///
    /// OTP: `erts/preloaded/src/erlang.erl` line 7960 `stderr_to_stdout`
    /// option. Used by `peer.erl` when spawning attached child nodes.
    pub stderr_to_stdout: bool,
}

// ---------------------------------------------------------------------------
// PortMessage
// ---------------------------------------------------------------------------

/// A message produced by the stdout-reader tokio task, to be deposited in
/// the owner process mailbox by the scheduler or poll site.
///
/// OTP message shapes (all cite `erts/emulator/beam/io.c`):
/// - `{Port, {data, Bytes}}` -- stdout data arrived.
/// - `{Port, eof}` -- stdout reached EOF (child closed its write end), only
///   with the `eof` (soft-eof) open_port option.
/// - `{Port, {exit_status, N}}` -- child exited with status `N` (only with the
///   `exit_status` option).
/// - `{Port, closed}` -- port was closed (by `port_close/1` or owner exit).
/// - `Exit` -- the port terminated on natural child EOF without the `eof`
///   option. Carries an [`ExitReason`] (`normal` for a clean EOF). This is
///   *not* a mailbox message: the scheduler converts it into a port-exit
///   signal to the owner (`{'EXIT', Port, Reason}` to a trapping owner, or a
///   silent unlink for a non-trapping owner on a `normal` reason). OTP:
///   `driver_failure_eof` -> `driver_failure_term(ix, NIL, 1)` ->
///   `erts_deliver_port_exit(prt, prt->common.id, am_normal, 0, 0)`.
#[derive(Debug, Clone)]
pub enum PortMessage {
    /// Stdout data arrived from the child.
    Data(Vec<u8>),
    /// Child stdout closed (EOF on the pipe). Emitted only with the `eof`
    /// (soft-eof) option; otherwise EOF produces an [`Exit`](Self::Exit).
    Eof,
    /// Child exited with the given status code.
    ExitStatus(i32),
    /// Port was closed (port_close/1 or owner exit).
    Closed,
    /// The port terminated on natural child EOF (no `eof` option). Carries the
    /// port-exit reason (`ExitReason::Normal` for a clean EOF). Delivered to
    /// the owner as a port-exit *signal*, not a mailbox tuple.
    Exit(ExitReason),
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

    /// The owning process's full `erly_symbols::Pid`.
    ///
    /// Stored as the canonical identity type (ADR 0004) so that:
    /// - `port_info(Port, connected)` can return the Pid term without needing
    ///   scheduler context to reconstruct it from a raw numeric `u64`.
    /// - `{connect, NewPid}` ownership transfer can update the field directly.
    /// - `close_ports_for_owner` can match by equality rather than integer
    ///   comparison.
    ///
    /// OTP: `erts/emulator/beam/erl_port.h` `ErtsPortTaskHandle::connected`.
    pub owner_pid: ErlPid,

    /// The program name / path (for `port_info(name)`).
    pub name: String,

    /// The OS PID of the child process (for `port_info(os_pid)`).
    pub os_pid: Option<u32>,

    /// Whether `{Port, {data, Data}}` payloads are binaries or byte lists.
    pub binary_mode: bool,

    /// Stdin write handle, shared with the async write future.
    ///
    /// Wrapped in `Arc<AsyncMutex<Option<_>>>` so that a `trap_io` future can
    /// borrow it across an `.await` point without holding an exclusive reference
    /// to `Port`.  `None` after the port is closed or after a write error
    /// (broken pipe).
    pub stdin: Arc<AsyncMutex<Option<ChildStdin>>>,

    /// Pending messages from the stdout-reader task.
    pub messages: mpsc::Receiver<PortMessage>,

    /// The child process handle.  `None` after `close()` has been called.
    pub child: Option<Child>,

    /// Whether the port has been marked as closed (eof or explicit close).
    pub closed: bool,

    /// Count of bytes the port has delivered up to Erlang -- data read from
    /// the child's stdout/stderr and forwarded to the owner. Surfaced by
    /// `port_info(P, input)`.
    ///
    /// Shared with the stdout/stderr reader tokio tasks via `Arc` so they can
    /// accumulate from a background context. OTP: `prt->bytes_in`, incremented
    /// in `deliver_read_message` by the delivered data length
    /// (`erts/emulator/beam/io.c` line 6344; read by `erl_bif_info.c` line
    /// 3787, the `am_input` arm).
    ///
    /// Counts data-payload bytes only. For a spawn port in raw mode OTP's
    /// `hlen` (packet-header length) is 0, so this matches `prt->bytes_in`.
    pub bytes_in: Arc<AtomicU64>,

    /// Count of bytes Erlang has output to the port -- data written to the
    /// child's stdin via the `port_command`/write path. Surfaced by
    /// `port_info(P, output)`.
    ///
    /// OTP: `prt->bytes_out`, incremented in the port-command output path by
    /// the command payload length (`erts/emulator/beam/io.c` lines 1402 and
    /// 1514; read by `erl_bif_info.c` line 3794, the `am_output` arm).
    pub bytes_out: Arc<AtomicU64>,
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
    /// `data_notify` is a shared `Notify` the reader task fires after each
    /// successful channel send. The scheduler's idle-park path (`park_until_next_timer`)
    /// awaits this notify so it wakes immediately when port data arrives rather
    /// than sleeping until the next timer deadline or 1 ms spin expiry.
    ///
    /// OTP: `open_port({spawn_executable, Path}, Opts)` --
    /// `erts/preloaded/src/erlang.erl` line 7960;
    /// `erts/emulator/beam/io.c` `open_driver`.
    pub fn spawn(
        config: &PortConfig,
        id: ErlPort,
        owner_pid: ErlPid,
        handle: &tokio::runtime::Handle,
        data_notify: Arc<Notify>,
    ) -> Result<Self, std::io::Error> {
        use tokio::process::Command;

        // Build the tokio command.
        let mut cmd = Command::new(&config.program);
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true); // prevent child leak on Port drop or panic unwind

        // `stderr_to_stdout`: merge the child's stderr into the same stream the
        // owner receives as port data, so stderr output is delivered as
        // `{Port, {data, Bytes}}` alongside stdout.  We pipe stderr and drain it
        // in a dedicated reader task that forwards bytes through the same
        // message channel (see below).  Without the option, stderr inherits the
        // parent (DREAM) process stderr so child errors surface in logs.
        //
        // OTP: `erts/preloaded/src/erlang.erl` `stderr_to_stdout` option; the
        // driver dups the child's fd 2 onto fd 1 so both land on the same pipe.
        if config.stderr_to_stdout {
            cmd.stderr(Stdio::piped());
        } else {
            cmd.stderr(Stdio::inherit());
        }

        if let Some(cd) = &config.cd {
            cmd.current_dir(cd);
        }

        // Base environment: the VM-owned env table, NOT the C environ.
        //
        // `os:putenv/2` writes a VM table (`dreamvm_resources::env_store`)
        // rather than the global C environ -- mutating `environ` from a multi-
        // scheduler VM would be unsound (`std::env::set_var` is `unsafe` in
        // edition 2024).  So a child must take its base environment from that
        // table, otherwise `os:putenv("K","V")` followed by
        // `open_port({spawn, ...})` would not show `K` to the child.  We clear
        // the inherited environ and re-seed from the table snapshot; the table
        // is itself seeded from `std::env::vars()` on first access, so a child
        // still sees the host environment a fresh VM was started with.
        //
        // OTP: the port driver spawns the child with the global `erts_osenv_t`
        // (`erts/emulator/sys/unix/sys_drivers.c` `open_driver`) as the base,
        // then merges the per-port `{env, [...]}` overrides on top.
        cmd.env_clear();
        for (key, val) in dreamvm_resources::env_store::snapshot() {
            cmd.env(key, val);
        }

        // Apply environment overrides from the `{env, [...]}` option on top of
        // the table base.
        //
        // OTP: `erts/emulator/sys/unix/sys_drivers.c` `open_driver` passes
        // each `{Key, Val}` pair to the child's environment; `{Key, false}`
        // removes the variable from the inherited set.
        for (key, val) in &config.env {
            match val {
                Some(v) => {
                    cmd.env(key, v);
                }
                None => {
                    cmd.env_remove(key);
                }
            }
        }

        // `tokio::process::Command::spawn` is synchronous (it calls
        // `std::process::Command::spawn` internally -- fork/exec -- with no
        // async I/O). The original `handle.block_on(async { cmd.spawn() })`
        // wrapper was unnecessary. We just need a runtime context active so
        // tokio can register the child process for SIGCHLD handling; `enter`
        // does that without driving any futures.
        //
        // OTP: `open_port` returns synchronously once the OS fork succeeds
        // (`erts/emulator/beam/io.c` `open_driver`); there is no yield.
        let _enter = handle.enter();
        let mut child = cmd.spawn()?;

        let os_pid = child.id();
        let stdin = child.stdin.take();
        let stdout: Option<ChildStdout> = child.stdout.take();
        // When `stderr_to_stdout` is set we piped stderr above; take the handle
        // so a dedicated reader task can forward it into the same data channel.
        let stderr: Option<tokio::process::ChildStderr> = if config.stderr_to_stdout {
            child.stderr.take()
        } else {
            None
        };

        // Create channel for messages from the reader task.
        let (tx, rx) = mpsc::channel::<PortMessage>(64);

        // Byte counters for `port_info(P, input | output)`. `bytes_in` is
        // shared with the stdout/stderr reader tasks so they can accumulate
        // delivered-data lengths from their background context; `bytes_out` is
        // incremented on the write path (`Port::write`).
        let bytes_in = Arc::new(AtomicU64::new(0));
        let bytes_out = Arc::new(AtomicU64::new(0));

        // `stderr_to_stdout`: drain stderr in raw mode and forward each chunk
        // as a `PortMessage::Data` through the same channel, matching OTP's
        // fd-level merge.  Spawned before the stdout reader so an early stderr
        // write is not lost.  Holds its own `tx` clone; the stdout reader's EOF
        // path still drives child reaping and exit/eof emission.
        if let Some(stderr) = stderr {
            let tx_err = tx.clone();
            let notify_err = Arc::clone(&data_notify);
            let bytes_in_err = Arc::clone(&bytes_in);
            handle.spawn(async move {
                read_stderr_raw(stderr, &tx_err, &notify_err, &bytes_in_err).await;
            });
        }

        // Spawn the stdout-reader task.
        //
        // The task applies the packet framing mode and:
        // 1. Reads stdout into Data messages (framed per `config.packet`).
        // 2. After EOF, awaits child.wait() and conditionally emits ExitStatus
        //    (only when the `exit_status` open_port option was set).
        // 3. On EOF, with the `eof` (soft-eof) option emits `Eof` and the port
        //    stays open; without it emits `Exit(Normal)` -- the port-exit
        //    signal the scheduler delivers to the owner and then terminates the
        //    port. `exit_status` and the exit signal are independent: with
        //    `exit_status` the `ExitStatus` message precedes the `Exit` signal.
        //
        // OTP: `erts/emulator/beam/io.c` `deliver_read_message` line 3353;
        // `driver_failure_eof` / `erts_deliver_port_exit` for the EOF signal.
        if let Some(stdout) = stdout {
            let want_eof = config.eof;
            let want_exit_status = config.exit_status;
            let packet_mode = config.packet;
            // child is taken from self.child for the reader task so it can
            // await wait().  Port::close() handles the case where child is
            // already None (taken by the reader task after natural exit).
            // We move the child into the task; self.child is set to None here.
            let mut child_for_task = child;
            let notify_for_task = Arc::clone(&data_notify);
            let bytes_in_for_task = Arc::clone(&bytes_in);
            handle.spawn(async move {
                let eof = read_stdout_framed(
                    stdout,
                    packet_mode,
                    &tx,
                    &notify_for_task,
                    &bytes_in_for_task,
                )
                .await;
                if eof {
                    // Stdout is at EOF.  Reap the child to capture exit status
                    // and avoid zombies, regardless of options.
                    let exit_code = match child_for_task.wait().await {
                        Ok(status) => status.code().unwrap_or(-1),
                        Err(_) => -1,
                    };
                    if want_exit_status && tx.send(PortMessage::ExitStatus(exit_code)).await.is_ok()
                    {
                        notify_for_task.notify_one();
                    }
                    if want_eof {
                        // `eof` (soft-eof) option: deliver the `{Port, eof}`
                        // message and suppress the port-exit signal. OTP:
                        // `driver_failure_term` with the `SOFT_EOF` state flag
                        // delivers `am_eof` and does *not* call
                        // `erts_deliver_port_exit` (`io.c` line 3955).
                        if tx.send(PortMessage::Eof).await.is_ok() {
                            notify_for_task.notify_one();
                        }
                    } else {
                        // No `eof` option: the port terminates on EOF and the
                        // owner receives a port-exit signal with reason
                        // `normal`. This fires regardless of the `exit_status`
                        // option (which only *adds* the `{Port, {exit_status,
                        // N}}` message ahead of the signal). OTP:
                        // `driver_failure_eof` -> `driver_failure_term(ix, NIL,
                        // 1)` -> `erts_deliver_port_exit(prt, prt->common.id,
                        // am_normal, 0, 0)` (`io.c` lines 7213, 7268).
                        if tx.send(PortMessage::Exit(ExitReason::Normal)).await.is_ok() {
                            notify_for_task.notify_one();
                        }
                    }
                }
            });

            return Ok(Self {
                id,
                owner_pid,
                name: config.program.clone(),
                os_pid,
                binary_mode: config.binary_mode,
                stdin: Arc::new(AsyncMutex::new(stdin)),
                messages: rx,
                child: None, // child moved into reader task
                closed: false,
                bytes_in,
                bytes_out,
            });
        }

        Ok(Self {
            id,
            owner_pid,
            name: config.program.clone(),
            os_pid,
            binary_mode: config.binary_mode,
            stdin: Arc::new(AsyncMutex::new(stdin)),
            messages: rx,
            child: Some(child),
            closed: false,
            bytes_in,
            bytes_out,
        })
    }

    /// Write bytes to the child's stdin.
    ///
    /// Returns `Ok(BifReturn::Term(true_atom))` on success (sync path) or
    /// `Ok(BifReturn::Trap(future))` (scheduler slot path, parks the caller
    /// until the write completes). Returns `Err(badarg)` if the port stdin is
    /// closed or if the write fails (child exited / pipe broken).
    ///
    /// The write is driven via `trap_io` (chunk 5 path): when called during a
    /// scheduler slot (`owning_pid_attribution()` is `Some`), `trap_io` spawns
    /// a tokio task for the write and returns `BifReturn::Trap(future)`. When
    /// called off-slot (unit tests), `trap_io` falls back to synchronous
    /// `block_on` and returns `BifReturn::Term(result)`.
    ///
    /// The stdin handle is shared via `Arc<AsyncMutex<_>>` so it can be moved
    /// into the async future without exclusive ownership of `Port`.
    ///
    /// OTP: `port_command(Port, Data)` -- `erl_port.c` `erts_port_command`.
    /// The BEAM process is suspended until the port accepts the command; the
    /// write is genuinely async (the pipe buffer may be full).
    pub fn write(&mut self, data: &[u8]) -> Result<BifReturn, Exception> {
        let stdin_arc = Arc::clone(&self.stdin);
        let bytes_out = Arc::clone(&self.bytes_out);
        let data = data.to_vec();
        let fut = async move {
            let true_atom =
                Term::atom(erly_symbols::Atom::from_utf8(b"true").expect("static atom"));
            let error_atom =
                Term::atom(erly_symbols::Atom::from_utf8(b"error").expect("static atom"));
            let mut guard = stdin_arc.lock().await;
            match guard.as_mut() {
                None => {
                    // Stdin was already closed (port closed or prior write error).
                    // Return the error atom; the caller raises `badarg`.
                    error_atom
                }
                Some(stdin) => match stdin.write_all(&data).await {
                    Ok(()) => {
                        // Count only bytes actually written to the child's
                        // stdin. OTP increments `prt->bytes_out` once the
                        // driver has accepted the command payload
                        // (`io.c` lines 1402 / 1514).
                        bytes_out.fetch_add(data.len() as u64, Ordering::Relaxed);
                        true_atom
                    }
                    Err(_) => {
                        // Broken pipe: clear the handle so subsequent writes
                        // immediately fail rather than hanging on a closed pipe.
                        *guard = None;
                        error_atom
                    }
                },
            }
        };
        dreamvm_bif_inet::trap_io(fut)
    }

    /// Close the port: signal the child (if still running), close stdin, and
    /// mark the port as closed.
    ///
    /// Does NOT deliver the `{Port, closed}` mailbox message -- that is the
    /// caller's responsibility after this function returns, using the port's
    /// `id` and `owner_pid`.
    ///
    /// The child kill + wait is fire-and-forget via `handle.spawn`. OTP's
    /// `port_close/1` (`erl_port.c` `close_port`) does not require the owner
    /// to synchronously block on child exit: the driver infrastructure handles
    /// cleanup asynchronously. Blocking the scheduler thread here would freeze
    /// every other BEAM process until the OS reaps the child.
    pub fn close(&mut self, handle: &tokio::runtime::Handle) {
        self.closed = true;
        // Close the write end of the pipe by clearing the stdin handle.  This
        // signals EOF to the child's stdin reader.
        {
            // Best-effort: if we can lock synchronously, clear; otherwise the
            // AsyncMutex will be dropped when the Arc refcount reaches zero.
            if let Ok(mut guard) = self.stdin.try_lock() {
                *guard = None;
            }
        }
        // Kill the child and reap it asynchronously to avoid zombies.  Using
        // `handle.spawn` (fire-and-forget) rather than `handle.block_on` so
        // the scheduler thread is not stalled while the OS reaps the child.
        //
        // OTP: `close_port` sends SIGKILL and returns; the driver infrastructure
        // waits on the child asynchronously (`erts/emulator/beam/erl_port.c`
        // `erts_do_exit_port`).  DREAM's fire-and-forget matches this model.
        if let Some(mut child) = self.child.take() {
            handle.spawn(async move {
                let _ = child.kill().await;
                let _ = child.wait().await;
            });
        }
    }

    /// Transfer port ownership to a new process (`{connect, Pid}` command).
    ///
    /// Updates `owner_pid` to `new_owner`. The caller is responsible for
    /// any notifications (OTP sends `{Port, connected}` to the old owner
    /// -- that delivery is handled by the BIF caller, not here).
    ///
    /// OTP: `erlang:port_connect(Port, Pid)` --
    /// `erts/preloaded/src/erlang.erl` line 12069;
    /// `erts/emulator/beam/erl_port.c` `erts_port_connect`.
    pub fn connect(&mut self, new_owner: ErlPid) {
        self.owner_pid = new_owner;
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
// Packet-mode stdout reader
// ---------------------------------------------------------------------------

/// Read stdout from a port and dispatch `PortMessage::Data` frames per
/// `packet_mode`, sending each into `tx`.
///
/// Fires `notify.notify_one()` after each successful channel send so the
/// scheduler's idle-park path wakes immediately on new port data instead of
/// sleeping until the next timer deadline.
///
/// Returns `true` when stdout reaches EOF (normal path); returns `false` if
/// the channel was closed (receiver dropped, meaning the port was closed
/// before EOF -- the caller should not reap the child or emit exit messages
/// in that case).
///
/// OTP: `erts/emulator/beam/io.c` `read_port` and
/// `deliver_read_message` -- the packet mode is applied before
/// delivery so each `{Port, {data, Bytes}}` message carries a
/// single framed unit.
async fn read_stdout_framed(
    stdout: ChildStdout,
    mode: PacketMode,
    tx: &mpsc::Sender<PortMessage>,
    notify: &Notify,
    bytes_in: &AtomicU64,
) -> bool {
    match mode {
        PacketMode::Raw => read_raw(stdout, tx, notify, bytes_in).await,
        PacketMode::N1 => read_n_byte_prefix(stdout, tx, notify, bytes_in, 1).await,
        PacketMode::N2 => read_n_byte_prefix(stdout, tx, notify, bytes_in, 2).await,
        PacketMode::N4 => read_n_byte_prefix(stdout, tx, notify, bytes_in, 4).await,
        PacketMode::Line => read_lines(stdout, tx, notify, bytes_in).await,
    }
}

/// Raw mode: forward bytes as they arrive from the OS.
///
/// Each `read()` syscall produces one `PortMessage::Data`.  This matches
/// OTP's behaviour: the BEAM does not accumulate raw bytes; it delivers
/// whatever the driver handed up.
///
/// Fires `notify.notify_one()` after each successful send.
async fn read_raw(
    mut stdout: ChildStdout,
    tx: &mpsc::Sender<PortMessage>,
    notify: &Notify,
    bytes_in: &AtomicU64,
) -> bool {
    let mut buf = vec![0u8; 4096];
    loop {
        match stdout.read(&mut buf).await {
            Ok(0) => return true, // EOF
            Ok(n) => {
                if tx.send(PortMessage::Data(buf[..n].to_vec())).await.is_err() {
                    return false; // receiver dropped
                }
                bytes_in.fetch_add(n as u64, Ordering::Relaxed);
                notify.notify_one();
            }
            Err(_) => return true, // read error -- treat as EOF
        }
    }
}

/// Drain a child's stderr (raw) and forward each chunk as `PortMessage::Data`.
///
/// Used only when the `stderr_to_stdout` option is set: OTP merges fd 2 onto
/// fd 1 so stderr arrives on the same stream as stdout.  We mirror that by
/// sending stderr bytes through the same channel as `Data` frames.  Framing
/// (`{packet, N}`) is not applied to the stderr side: a merged stream has no
/// well-defined per-source framing, and OTP's merge is a raw fd dup.
///
/// Fires `notify.notify_one()` after each successful send.
async fn read_stderr_raw(
    mut stderr: tokio::process::ChildStderr,
    tx: &mpsc::Sender<PortMessage>,
    notify: &Notify,
    bytes_in: &AtomicU64,
) {
    let mut buf = vec![0u8; 4096];
    loop {
        match stderr.read(&mut buf).await {
            Ok(0) => return, // EOF on stderr
            Ok(n) => {
                if tx.send(PortMessage::Data(buf[..n].to_vec())).await.is_err() {
                    return; // receiver dropped
                }
                bytes_in.fetch_add(n as u64, Ordering::Relaxed);
                notify.notify_one();
            }
            Err(_) => return,
        }
    }
}

/// Length-prefix framing: read a `prefix_bytes`-byte big-endian length,
/// then read exactly that many data bytes, deliver as one `PortMessage::Data`.
///
/// OTP: `erts/emulator/beam/io.c` packet-1/2/4 paths use a fixed-size
/// header followed by `len` data bytes.  The header is consumed and not
/// included in the delivered data.
///
/// Fires `notify.notify_one()` after each successful send.
async fn read_n_byte_prefix(
    mut stdout: ChildStdout,
    tx: &mpsc::Sender<PortMessage>,
    notify: &Notify,
    bytes_in: &AtomicU64,
    prefix_bytes: usize,
) -> bool {
    let mut hdr = vec![0u8; prefix_bytes];
    loop {
        // Read the length header.
        match stdout.read_exact(&mut hdr).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return true,
            Err(_) => return true,
        }
        // Decode big-endian length.
        let len = match prefix_bytes {
            1 => hdr[0] as usize,
            2 => u16::from_be_bytes([hdr[0], hdr[1]]) as usize,
            4 => u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize,
            _ => unreachable!("only 1/2/4 byte prefixes are valid"),
        };
        // Read exactly `len` data bytes.
        let mut data = vec![0u8; len];
        match stdout.read_exact(&mut data).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return true,
            Err(_) => return true,
        }
        let len = data.len();
        if tx.send(PortMessage::Data(data)).await.is_err() {
            return false;
        }
        bytes_in.fetch_add(len as u64, Ordering::Relaxed);
        notify.notify_one();
    }
}

/// Line mode: deliver one newline-terminated line per `PortMessage::Data`.
///
/// The newline character (`\n`) is stripped before delivery, matching OTP's
/// `{packet, line}` behaviour.  Carriage returns (`\r`) before the newline
/// are preserved (OTP does not strip CR; only `\n` is the delimiter).
///
/// OTP: `erts/emulator/beam/io.c` `ERTS_PORT_IOFLAGS_IS_LINE` path.
///
/// Fires `notify.notify_one()` after each successful send.
async fn read_lines(
    stdout: ChildStdout,
    tx: &mpsc::Sender<PortMessage>,
    notify: &Notify,
    bytes_in: &AtomicU64,
) -> bool {
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => return true, // EOF
            Ok(_) => {
                // Strip the trailing newline; deliver the rest as bytes.
                let bytes = if line.ends_with('\n') {
                    line.as_bytes()[..line.len() - 1].to_vec()
                } else {
                    line.as_bytes().to_vec()
                };
                let len = bytes.len();
                if tx.send(PortMessage::Data(bytes)).await.is_err() {
                    return false;
                }
                bytes_in.fetch_add(len as u64, Ordering::Relaxed);
                notify.notify_one();
            }
            Err(_) => return true,
        }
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

    fn test_owner() -> ErlPid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
        ErlPid::new(node, 1, 0, 0)
    }

    fn raw_config(program: &str, args: Vec<String>) -> PortConfig {
        PortConfig {
            program: program.to_string(),
            args,
            binary_mode: true,
            ..Default::default()
        }
    }

    #[test]
    fn spawn_echo_and_drain_data() {
        let handle = local_handle();
        let cfg = raw_config("/bin/echo", vec!["hello".to_string()]);
        let id = make_port_id(1);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/echo must succeed");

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
        let cfg = raw_config("/bin/cat", vec![]);
        let id = make_port_id(2);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/cat must succeed");

        // Write a line to cat's stdin.  `trap_io` falls back to `block_on`
        // when no scheduler slot is active.  Enter the runtime context so
        // `Handle::try_current()` inside `trap_io` succeeds.
        let result = {
            let _guard = handle.enter();
            port.write(b"ping\n")
        };
        result.expect("write must succeed");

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
        let cfg = raw_config("/bin/cat", vec![]);
        let id = make_port_id(3);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/cat must succeed");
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
            binary_mode: true,
            exit_status: true,
            ..Default::default()
        };
        let id = make_port_id(4);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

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

    /// Verify that `PortConfig::default()` matches the BEAM-documented
    /// defaults: no `cd`, byte-stream mode (`binary_mode: false`), `eof:
    /// false`, `exit_status: false`, `PacketMode::Raw`, empty env, and
    /// `stderr_to_stdout: false`.
    ///
    /// This test exists to catch regressions if a new field's default is
    /// set incorrectly -- a silent wrong default here would silently change
    /// port behaviour for every call site that uses struct-update syntax.
    #[test]
    fn port_config_default_matches_beam_defaults() {
        let cfg = PortConfig::default();
        assert_eq!(cfg.program, "", "default program must be empty string");
        assert!(cfg.args.is_empty(), "default args must be empty");
        assert!(cfg.cd.is_none(), "default cd must be None (inherit cwd)");
        assert!(!cfg.binary_mode, "default binary_mode must be false");
        assert!(!cfg.eof, "default eof must be false");
        assert!(!cfg.exit_status, "default exit_status must be false");
        assert_eq!(
            cfg.packet,
            PacketMode::Raw,
            "default packet mode must be Raw (no framing)"
        );
        assert!(cfg.env.is_empty(), "default env overrides must be empty");
        assert!(
            !cfg.stderr_to_stdout,
            "default stderr_to_stdout must be false"
        );
    }

    #[test]
    fn stderr_to_stdout_merges_child_stderr_into_data_stream() {
        // OTP's `stderr_to_stdout` option routes the child's stderr into the
        // same stream the owner receives as port data.  Validated against OTP
        // 29.0.1: `open_port({spawn, "echo err 1>&2"}, [stderr_to_stdout])`
        // delivers `{P, {data, <<"err\n">>}}`.
        //
        // OTP: `erts/preloaded/src/erlang.erl` `stderr_to_stdout` option.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "echo err 1>&2".to_string()],
            binary_mode: true,
            stderr_to_stdout: true,
            ..Default::default()
        };
        let id = make_port_id(6);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/sh must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        let merged: Vec<u8> = msgs
            .iter()
            .filter_map(|m| {
                if let PortMessage::Data(b) = m {
                    Some(b.clone())
                } else {
                    None
                }
            })
            .flatten()
            .collect();
        assert_eq!(
            merged, b"err\n",
            "stderr_to_stdout must merge child stderr into the port data stream"
        );

        port.close(&handle);
    }

    #[test]
    fn no_exit_status_without_option() {
        // Without exit_status: true, no ExitStatus message is emitted.
        let handle = local_handle();
        let cfg = raw_config("/bin/true", vec![]);
        let id = make_port_id(5);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        let has_exit = msgs.iter().any(|m| matches!(m, PortMessage::ExitStatus(_)));
        assert!(
            !has_exit,
            "without exit_status option, no ExitStatus message must be emitted"
        );
    }

    #[test]
    fn natural_eof_emits_port_exit_normal_without_options() {
        // No `eof`, no `exit_status`: a clean child EOF emits a single
        // `PortMessage::Exit(Normal)` -- the port-exit signal the scheduler
        // delivers to the owner. OTP: `driver_failure_eof` ->
        // `erts_deliver_port_exit(prt, id, am_normal, 0, 0)`.
        let handle = local_handle();
        let cfg = raw_config("/bin/true", vec![]);
        let id = make_port_id(7);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        let exit_reason = msgs.iter().find_map(|m| {
            if let PortMessage::Exit(r) = m {
                Some(r.clone())
            } else {
                None
            }
        });
        assert_eq!(
            exit_reason,
            Some(ExitReason::Normal),
            "natural EOF without options must emit Exit(Normal), got {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| matches!(m, PortMessage::Eof)),
            "no `eof` option => no {{Port, eof}} message"
        );
    }

    #[test]
    fn eof_option_suppresses_port_exit_signal() {
        // With the `eof` (soft-eof) option, EOF delivers `{Port, eof}` and the
        // port-exit signal is suppressed. OTP: `driver_failure_term` with the
        // `SOFT_EOF` state flag delivers `am_eof` and does *not* call
        // `erts_deliver_port_exit`.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/true".to_string(),
            binary_mode: true,
            eof: true,
            ..Default::default()
        };
        let id = make_port_id(8);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        assert!(
            msgs.iter().any(|m| matches!(m, PortMessage::Eof)),
            "`eof` option must deliver {{Port, eof}}, got {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| matches!(m, PortMessage::Exit(_))),
            "`eof` option must suppress the port-exit signal, got {msgs:?}"
        );
    }

    #[test]
    fn exit_status_still_followed_by_port_exit_signal() {
        // With `exit_status` but no `eof`: OTP delivers `{Port, {exit_status,
        // N}}` AND then the `{'EXIT', Port, normal}` signal. The status message
        // does not replace the exit signal. Probed against OTP 29.0.1.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/true".to_string(),
            binary_mode: true,
            exit_status: true,
            ..Default::default()
        };
        let id = make_port_id(9);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        assert!(
            msgs.iter().any(|m| matches!(m, PortMessage::ExitStatus(0))),
            "exit_status:true must deliver ExitStatus(0), got {msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| matches!(m, PortMessage::Exit(ExitReason::Normal))),
            "exit_status does not replace the port-exit signal, got {msgs:?}"
        );
        // Ordering: the status message precedes the exit signal.
        let status_pos = msgs
            .iter()
            .position(|m| matches!(m, PortMessage::ExitStatus(_)));
        let exit_pos = msgs.iter().position(|m| matches!(m, PortMessage::Exit(_)));
        assert!(
            status_pos < exit_pos,
            "{{Port,{{exit_status,N}}}} must precede the exit signal, got {msgs:?}"
        );
    }
}
