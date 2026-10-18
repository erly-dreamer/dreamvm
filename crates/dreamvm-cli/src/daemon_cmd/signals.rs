//! Shutdown signals, the break menu, OOM and crash dumps, and `sd_notify`.

use super::*;

/// Persistent SIGTERM/SIGINT receivers for the orderly-shutdown trigger.
///
/// Interactive-shell exception: when SIGINT arrives while a raw interactive tty
/// REPL is up ([`dreamvm_bif_erlang::prim_tty::raw_tty_active`] -- `dreamvm erl`,
/// `iex`, an Elixir `-user` shell), it does NOT resolve this future. Instead it
/// raises the ERTS break handler (the `BREAK:` menu) the way OTP does -- the
/// menu's `c`ontinue returns to the prompt (so we keep waiting), and its
/// `a`bort halts the VM directly (the process exits inside the handler, so this
/// receiver keeps waiting). SIGTERM always resolves (a daemon-style shutdown),
/// matching OTP where Ctrl+C is a break but SIGTERM still terminates the node.
///
/// The raw-tty check is made when the signal arrives, not up front: the tty is
/// not put into raw mode until `user_drv` starts well after boot, so the
/// routing decision must be dynamic. When no raw tty is up (daemon, `-noshell`
/// pipe, non-tty), SIGINT resolves and drives the orderly drain exactly as
/// before.
///
/// The streams are created before the boot watchdog is aborted and then kept
/// for the whole serve loop. This closes both signal-loss windows: the boot to
/// serve handoff and the repeated cancellation of a short-lived signal future
/// by the serve loop's polling timer.
#[cfg(unix)]
pub(super) struct ShutdownSignals {
    term: Option<tokio::signal::unix::Signal>,
    intr: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl ShutdownSignals {
    pub(super) fn new() -> Self {
        use tokio::signal::unix::{SignalKind, signal};

        Self {
            term: signal(SignalKind::terminate()).ok(),
            intr: signal(SignalKind::interrupt()).ok(),
        }
    }

    pub(super) async fn recv(&mut self) {
        enum Received {
            Terminate,
            Interrupt,
        }

        loop {
            let received = match (&mut self.term, &mut self.intr) {
                (Some(term), Some(intr)) => tokio::select! {
                    _ = term.recv() => Received::Terminate,
                    _ = intr.recv() => Received::Interrupt,
                },
                (Some(term), None) => {
                    term.recv().await;
                    Received::Terminate
                }
                (None, Some(intr)) => {
                    intr.recv().await;
                    Received::Interrupt
                }
                (None, None) => {
                    let _ = tokio::signal::ctrl_c().await;
                    Received::Interrupt
                }
            };

            match received {
                Received::Terminate => return,
                Received::Interrupt => {
                    if dreamvm_bif_erlang::prim_tty::raw_tty_active() {
                        // The menu performs synchronous tty reads and scheduler
                        // query round-trips. Mark that blocking section so a
                        // single-worker runtime supplies a replacement worker
                        // for the scheduler's idle-park timers and I/O tasks.
                        tokio::task::block_in_place(handle_break_signal);
                    } else {
                        return;
                    }
                }
            }
        }
    }

    /// Receive the next termination signal without interactive Ctrl-C routing.
    /// Once shutdown has begun, either TERM or INT means "stop now".
    async fn recv_forced(&mut self) -> i32 {
        match (&mut self.term, &mut self.intr) {
            (Some(term), Some(intr)) => tokio::select! {
                _ = term.recv() => 143,
                _ = intr.recv() => 130,
            },
            (Some(term), None) => {
                term.recv().await;
                143
            }
            (None, Some(intr)) => {
                intr.recv().await;
                130
            }
            (None, None) => {
                let _ = tokio::signal::ctrl_c().await;
                130
            }
        }
    }
}

#[cfg(not(unix))]
struct ShutdownSignals;

#[cfg(not(unix))]
impl ShutdownSignals {
    fn new() -> Self {
        Self
    }

    async fn recv(&mut self) {
        let _ = tokio::signal::ctrl_c().await;
    }

    async fn recv_forced(&mut self) -> i32 {
        let _ = tokio::signal::ctrl_c().await;
        1
    }
}

/// After graceful shutdown has started, make a second termination signal an
/// immediate operator override.
///
/// Tokio keeps its process-wide Unix signal handler installed after a
/// [`Signal`](tokio::signal::unix::Signal) stream is dropped, so merely leaving
/// [`ShutdownSignals::recv`] does not restore the operating system's default
/// disposition. Move the persistent streams into a task that consumes the next
/// signal and terminates the process explicitly; re-registering here would add
/// another signal-loss window.
pub(super) fn arm_forced_shutdown_signal(mut signals: ShutdownSignals) {
    spawn_daemon_future(async move {
        let code = signals.recv_forced().await;
        daemon_enote!("dreamvm daemon: second shutdown signal -- forcing exit");
        dreamvm_bif_erlang::prim_tty::force_restore_tty();
        dreamvm_resources::process_exit::exit(code);
    });
}

/// The scheduler's [`dreamvm_sched::SubstrateQuery`] sender, published by
/// [`drive_scheduler_until_signal`] once the primary scheduler is built.
///
/// The break handler runs on the tokio SIGINT task, which does not own the
/// ProcessState, ResidentStore, code server, or ETS registry (ADR 0014). To render the
/// state-dump info keys it round-trips a `SubstrateQuery::BreakInfo` to the
/// scheduler thread over this sender and blocks on the reply -- the same
/// authoritative-read hatch the global host's liveness reads use (ADR 0015
/// C10). `None` until the scheduler is up (a Ctrl+C during early boot finds no
/// sender and the info keys reprint the menu, never wedging).
pub(super) static BREAK_QUERY_TX: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::mpsc::Sender<dreamvm_sched::SubstrateQuery>>>,
> = std::sync::OnceLock::new();

/// Publish the scheduler query sender for the break handler. Called once per
/// boot from [`drive_scheduler_until_signal`].
pub(super) fn set_break_query_sender(tx: std::sync::mpsc::Sender<dreamvm_sched::SubstrateQuery>) {
    let slot = BREAK_QUERY_TX.get_or_init(|| std::sync::Mutex::new(None));
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
}

/// Render a break-menu state dump by round-tripping a query to the scheduler.
/// Returns `None` if no scheduler sender is published yet or the scheduler does
/// not answer within the query bound -- the handler then reprints the menu
/// rather than rendering nothing, so the key is never silently swallowed.
#[cfg(unix)]
pub(super) fn break_info(kind: dreamvm_sched::BreakInfoKind) -> Option<String> {
    let slot = BREAK_QUERY_TX.get()?;
    let tx = slot.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
    dreamvm_sched::query_break_info(&tx, kind)
}

/// One key read from the break tty: a byte, end-of-input, or the wall-clock
/// bound elapsed (also stands in for a hard read error). See [`read_break_key`].
#[cfg(unix)]
pub(super) enum BreakKey {
    /// A keystroke byte the break dispatch acts on.
    Byte(u8),
    /// EOF on stdin (Ctrl+D in cooked mode / closed pty): OTP's `sys_get_key`
    /// returns <= 0 -> `erts_exit(0)`.
    Eof,
    /// No key arrived within the bound, or a hard read error. The caller treats
    /// this as `c`ontinue so a wedged terminal cannot strand the VM (OTP blocks
    /// forever here; DREAM bounds it).
    Timeout,
}

/// Read ONE key from the break tty, honouring the O_NONBLOCK reader.
///
/// The tty is in VMIN=1 raw mode, but `tty_init` set O_NONBLOCK on stdin for the
/// async reader, so a `read` may return EAGAIN before the keystroke lands. Poll
/// for readiness with a short backoff, bounded by `deadline` so a wedged terminal
/// cannot hang the handler. Shared by the top-level break menu and the `k`
/// process-killer sub-loop so both honour the exact same read semantics.
#[cfg(unix)]
pub(super) fn read_break_key(deadline: std::time::Instant) -> BreakKey {
    use rustix::stdio::stdin;
    loop {
        if std::time::Instant::now() >= deadline {
            return BreakKey::Timeout;
        }
        let mut byte = [0u8; 1];
        match rustix::io::read(stdin(), &mut byte) {
            Ok(0) => return BreakKey::Eof,
            Ok(_) => return BreakKey::Byte(byte[0]),
            Err(rustix::io::Errno::AGAIN) | Err(rustix::io::Errno::INTR) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            // Hard read error: treat as continue rather than strand the VM.
            Err(_) => return BreakKey::Timeout,
        }
    }
}

/// Fetch the process-killer listing by round-tripping a query to the scheduler.
/// `None` if no scheduler sender is published yet or it did not answer in the
/// bound -- the `k` sub-loop then just returns to the shell.
#[cfg(unix)]
pub(super) fn break_process_killer_list() -> Option<Vec<dreamvm_sched::ProcessKillEntry>> {
    let slot = BREAK_QUERY_TX.get()?;
    let tx = slot.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
    dreamvm_sched::query_process_killer_list(&tx)
}

/// Deliver a `kill` exit signal to `pid` by round-tripping a query to the
/// scheduler. `false` if no scheduler sender is published, it did not answer, or
/// the target was already dead.
#[cfg(unix)]
pub(super) fn break_kill_process(pid: dreamvm_term::Pid) -> bool {
    let Some(slot) = BREAK_QUERY_TX.get() else {
        return false;
    };
    let Some(tx) = slot.lock().unwrap_or_else(|p| p.into_inner()).clone() else {
        return false;
    };
    dreamvm_sched::query_kill_process(&tx, pid)
}

/// Drive the interactive `k` process-killer sub-loop -- DREAM's equivalent of
/// `erts/emulator/beam/break.c::process_killer`.
///
/// OTP prints a "Process Information" header, then walks the process table
/// newest-first and, per process, prints its `print_process_info` block, the
/// `(k)ill (n)ext (r)eturn:` prompt, and reads ONE key: `k` sends a `kill` exit
/// signal (`am_kill` from init) and advances, `n` advances, anything else
/// returns to the shell; EOF exits the VM.
///
/// DREAM cannot run that read on the scheduler thread (the keystrokes arrive
/// here, on the SIGINT/break-handler thread, ADR 0014), so the scheduler hands
/// this handler the whole listing up front (one [`dreamvm_sched::ProcessKillEntry`]
/// per process, each carrying its resolved pid + pre-rendered info block) via a
/// `SubstrateQuery::ProcessKillerList` round-trip, and a `k` keypress routes back
/// through a `SubstrateQuery::KillProcess` for that pid. `\n` is cooked to `\r\n`
/// for the raw tty exactly as the info-key dumps are.
#[cfg(unix)]
pub(super) fn run_process_killer(write: &dyn Fn(&[u8]), deadline: std::time::Instant) {
    let Some(entries) = break_process_killer_list() else {
        // No scheduler up / no answer: nothing to walk, back to the shell.
        return;
    };
    // OTP header (`erts_printf("\n\nProcess Information\n\n")` + the divider),
    // cooked for the raw tty.
    write(b"\r\n\r\nProcess Information\r\n\r\n");
    write(b"--------------------------------------------------\r\n");
    for entry in entries {
        write(entry.info.replace('\n', "\r\n").as_bytes());
        write(b"(k)ill (n)ext (r)eturn:\r\n");
        match read_break_key(deadline) {
            // `k`: kill the shown process, then advance to the next (OTP's
            // `case 'k': ...; break;` falls out of the switch into the walk).
            BreakKey::Byte(b'k') => {
                let _ = break_kill_process(entry.pid);
            }
            // `n`: advance without killing.
            BreakKey::Byte(b'n') => continue,
            // EOF: OTP `sys_get_key` <= 0 -> `erts_exit(0)`.
            BreakKey::Eof => halt_from_break(0),
            // `r` / any other key / the bound elapsing: OTP `default: return;`
            // -- leave the killer and return to the shell.
            _ => return,
        }
    }
}

/// Render the ERTS `BREAK:` menu, read ONE key, and dispatch it -- DREAM's
/// equivalent of `erts/emulator/beam/break.c::do_break`. OTP routes SIGINT to
/// this handler (not to the shell process); the menu lets the user abort,
/// continue, or inspect the VM.
///
/// Called only in interactive-shell mode (see [`ShutdownSignals::recv`]). The tty
/// is in raw mode (VMIN=1) owned by `user_drv`'s `prim_tty` reader; we set the
/// break-active gate (`prim_tty::set_break_active`) around the read so the BEAM
/// reader yields and does not steal the menu keystroke -- the analogue of OTP
/// blocking thread progress during `do_break`.
///
/// Dispatch (matching OTP `do_break`):
///   `a` / `q` / `*`  -> halt the VM, exit code 0 (abort)
///   `A`              -> halt with crash-dump request (exit code 1 here; a full
///                       crash dump is the documented follow-up)
///   `c`              -> continue: return to the shell
///   `v`              -> print the emulator version, return to the shell
///   `p`/`i`/`l`/`d`/`D`/`k` -> render the live-state dump, return to the shell
///   `\n`             -> reprint nothing, read again (OTP loops on newline)
///   any other key    -> reprint the menu and read again
///
/// `v` (version) is static -- it needs no live VM state, so it renders here in
/// the signal path exactly as OTP's `do_break` does. The state-dump info keys
/// (`p`/`i`/`l`/`d`/`D`/`k`) all walk live VM state (residents, code server,
/// node, ETS) that this handler does not hold: it runs in the SIGINT path with
/// the BEAM scheduler running on its own thread (ADR 0014). They round-trip a
/// [`dreamvm_sched::SubstrateQuery::BreakInfo`] to the scheduler thread over the
/// authoritative-read hatch (the same primitive the global host's liveness
/// reads use, ADR 0015 C10); the scheduler renders the OTP `break.c` layout
/// from DREAM's real tables (`Scheduler::render_break_info`) and replies. The
/// absolute numbers are DREAM-native (heap words, code sizes, table counts) --
/// the `statistics(io)` posture, documented at the renderer. An unrecognised
/// key falls through to OTP's "Invalid option" reprint, so those keys are never
/// silently swallowed -- they reprint the menu rather than acting as code.
#[cfg(unix)]
pub(super) fn handle_break_signal() {
    use rustix::stdio::stdout;

    // OTP's `do_break` clears the screen below the cursor on a tty (the shell's
    // tab-completion may have written there) then prints the help. We mirror the
    // observed OTP byte stream: leading `\r\n`, `ESC [ J` (clear-to-end), the
    // two help lines with CR-LF endings.
    const MENU: &[u8] = b"\r\n\x1b[JBREAK: (a)bort (A)bort with dump (c)ontinue (p)roc info (i)nfo\r\n       (l)oaded (v)ersion (k)ill (D)b-tables (d)istribution\r\n";

    // Gate the BEAM tty reader for the duration of the menu so it cannot consume
    // the abort keystroke (OTP blocks thread progress; we set a flag the
    // `prim_tty` reader honours).
    dreamvm_bif_erlang::prim_tty::set_break_active(true);

    // Second-Ctrl+C-exits, OTP-faithful. OTP's break runs with the terminal in
    // cooked mode (ISIG on), so a second Ctrl+C delivers SIGINT to the signal
    // dispatcher thread; `break_requested()` sees the flag still set (we are
    // inside `do_break`) and calls `erts_exit(ERTS_INTR_EXIT)`, which maps to
    // `exit(0)`. DREAM reads the break synchronously on this tokio signal task,
    // so the main SIGINT stream cannot observe a second Ctrl+C while we are in
    // the read loop. We mirror OTP with a sibling task: a fresh SIGINT stream
    // (tokio broadcasts a signal to every stream) that exits the moment a second
    // Ctrl+C arrives. It is aborted on the continue path so a later, separate
    // Ctrl+C re-opens the menu instead of exiting. Created AFTER the first
    // Ctrl+C was consumed, so it waits for the NEXT delivery, not the one that
    // opened the menu.
    let second_intr_watch = tokio::runtime::Handle::try_current().ok().map(|h| {
        h.spawn(async {
            use tokio::signal::unix::{SignalKind, signal};
            if let Ok(mut intr) = signal(SignalKind::interrupt()) {
                let _ = intr.recv().await;
                halt_from_break(0);
            }
        })
    });

    let write_all = |bytes: &[u8]| {
        let mut rest = bytes;
        while !rest.is_empty() {
            match rustix::io::write(stdout(), rest) {
                Ok(0) => break,
                Ok(n) => rest = &rest[n..],
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
        }
    };

    write_all(MENU);

    // Read one key at a time and dispatch, bounded so a wedged terminal cannot
    // hang the handler (see `read_break_key`).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let key = match read_break_key(deadline) {
            // No key within the bound / hard read error: behave as `c`ontinue
            // (do not strand the VM). Clear the gate and return to the shell.
            BreakKey::Timeout => break,
            // EOF on stdin: OTP's `sys_get_key` returns <= 0 -> `erts_exit(0)`.
            BreakKey::Eof => halt_from_break(0),
            BreakKey::Byte(key) => key,
        };
        match key {
            // a / q / * -> abort (halt the VM, exit 0).
            b'a' | b'q' | b'*' => halt_from_break(0),
            // Ctrl+D -> exit. OTP runs `do_break` with the terminal reset to
            // its initial COOKED mode (`erts_do_break_handling` ->
            // `tcsetattr(.., erl_sys_initial_tty_mode)`), so Ctrl+D is the
            // canonical VEOF: `read` returns 0, `sys_get_key` returns <= 0,
            // and `do_break` calls `erts_exit(0)`. DREAM reads the break in
            // RAW mode (VMIN=1), so Ctrl+D arrives as the byte 0x04 rather
            // than as EOF; we map it to the same exit so the user-visible
            // behaviour matches (pressing Ctrl+D at the break prompt quits).
            0x04 => halt_from_break(0),
            // A -> abort with crash dump. A full dump is a follow-up; halt
            // with a non-zero code so the abort-with-dump request is visible.
            b'A' => {
                write_all(b"Crash dump requested by user\r\n");
                halt_from_break(1);
            }
            // c -> continue: return to the shell.
            b'c' => break,
            // m -> return to the shell with no output. A hidden key: OTP
            // `do_break`'s `case 'm': return;` accepts it silently (it is not
            // listed in the menu helpstring). Without this arm DREAM would
            // reject `m` as "Invalid option", diverging from OTP.
            b'm' => break,
            // v -> emulator version. OTP `do_break` prints
            // `Erlang (BEAM) emulator version <ERTS_VSN>\n` (EMULATOR="BEAM",
            // ERLANG_VERSION = the ERTS version = `system_info(version)`) and
            // `return;`s to the shell. We source the version from the same
            // single point as `system_info(version)` so the two never drift.
            b'v' => {
                write_all(
                    format!(
                        "Erlang (BEAM) emulator version {}\n",
                        dreamvm_interp::pinned_erts_version()
                    )
                    .as_bytes(),
                );
                break;
            }
            // k -> interactive process killer. OTP `do_break`'s `case 'k':
            // process_killer(); return;` drives a per-process `(k)ill (n)ext
            // (r)eturn:` navigation and returns to the shell. DREAM drives the
            // same sub-loop here over the tty, routing each kill back to the
            // scheduler (see `run_process_killer`), then returns to the shell.
            b'k' => {
                run_process_killer(&write_all, deadline);
                break;
            }
            // State-dump info keys. OTP `do_break` renders each from live VM
            // state and `return;`s to the shell. DREAM cannot read the live
            // tables on this SIGINT thread (ADR 0014), so it round-trips a
            // `SubstrateQuery::BreakInfo` to the scheduler (see `break_info`)
            // and writes the rendered dump, cooking `\n` -> `\r\n` for the
            // raw tty. A `None` result (no scheduler up yet / it did not
            // answer in the bound) falls back to reprinting the menu so the
            // key is never silently swallowed.
            // `o` (port info) is a hidden key like `m`: accepted by
            // `do_break` (`case 'o': port_info(...); return;`) but not shown
            // in the helpstring.
            key @ (b'p' | b'i' | b'l' | b'd' | b'D' | b'o') => {
                use dreamvm_sched::BreakInfoKind;
                let kind = match key {
                    b'p' => BreakInfoKind::ProcInfo,
                    b'i' => BreakInfoKind::SystemInfo,
                    b'l' => BreakInfoKind::Loaded,
                    b'd' => BreakInfoKind::Distribution,
                    b'D' => BreakInfoKind::DbTables,
                    // The outer pattern restricts `key` to the info keys above
                    // plus `o` (port info).
                    _ => BreakInfoKind::PortInfo,
                };
                match break_info(kind) {
                    Some(text) => {
                        write_all(text.replace('\n', "\r\n").as_bytes());
                        break;
                    }
                    None => {
                        write_all(MENU);
                    }
                }
            }
            // newline: OTP loops without reprinting.
            b'\n' | b'\r' => continue,
            // Anything else: OTP reprints "Invalid option" + the menu.
            other => {
                let msg = format!(
                    "Invalid option '{}'. Please enter one of the following:\r\n",
                    other as char
                );
                write_all(msg.as_bytes());
                write_all(MENU);
            }
        }
    }

    // Continue path: stop watching for a second Ctrl+C (a later, independent
    // Ctrl+C must re-open the menu, not exit) and release the reader gate so the
    // shell resumes normally.
    if let Some(watch) = second_intr_watch {
        watch.abort();
    }
    dreamvm_bif_erlang::prim_tty::set_break_active(false);
}

/// Halt the VM from the break handler. Clears the break gate, then exits the
/// process with `code` -- OTP's `do_break` calls `erts_exit`, which terminates
/// the emulator immediately (no orderly app drain; the user asked to abort).
#[cfg(unix)]
pub(super) fn halt_from_break(code: i32) -> ! {
    dreamvm_bif_erlang::prim_tty::set_break_active(false);
    // OTP's `do_break` resets the terminal to its initial cooked mode before
    // `erts_exit`. `process::exit` skips `ShellState`'s Drop, so restore the
    // tty explicitly here (our `sys_tty_reset`) -- otherwise abort/Ctrl+D/EOF
    // from the break menu strand the terminal in raw mode.
    dreamvm_bif_erlang::prim_tty::force_restore_tty();
    dreamvm_resources::process_exit::exit(code);
}

// ---------------------------------------------------------------------------
// OOM (allocator error) hook
// ---------------------------------------------------------------------------

/// Process-global crashdump path snapshot for the OOM hook.
///
/// `std::alloc::set_alloc_error_hook` takes a bare `fn(Layout)` -- no
/// closure captures. We store the crashdump path and dump-seconds cap in
/// process-global statics so the hook can read them without capturing env.
///
/// `OnceLock` ensures the path is written exactly once at daemon startup and
/// is readable from the hook without a lock (after the first `get` succeeds).
/// A `None` result means "no explicit path configured; fall back to the
/// `ERL_CRASH_DUMP` env / default `erl_crash.dump`".
///
/// OTP reference: `erts/emulator/beam/erl_alloc.c::erts_alloc_error` writes
/// to the crashdump path on allocation failure.
pub(super) static OOM_CRASHDUMP_PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Dump-seconds cap for the OOM hook (seconds; 0 = no cap).
pub(super) static OOM_DUMP_SECONDS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Crashdump format for the OOM hook: 0 = Both, 1 = Cbor, 2 = Text.
/// Matches the discriminants of [`dreamvm_config::CrashdumpFormat`].
pub(super) static OOM_DUMP_FORMAT: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// VM-owned state made available to the process-wide panic hook after the
/// scheduler has been constructed.
#[derive(Default)]
pub(super) struct PanicCapture {
    pub(super) logging_backend: std::sync::OnceLock<Arc<dreamvm_logging::Backend>>,
    pub(super) crashdump: std::sync::OnceLock<dreamvm_sched::CrashDumpHandle>,
}

/// Install the allocator error hook that writes a crashdump before OOM abort.
///
/// # Stability gap
///
/// `std::alloc::set_alloc_error_hook` is tracked by Rust issue #51245 and
/// remains UNSTABLE as of Rust 1.92. This function conditionally compiles the
/// hook body behind `#[cfg(feature = "oom-hook")]`. Without the feature (the
/// stable default), this function is a no-op: OOM kills the process with the
/// standard "memory allocation of N bytes failed" message and no crashdump.
///
/// To enable the hook, add `oom-hook` to the feature set and compile with a
/// toolchain that has `#![feature(alloc_error_hook)]` available (nightly, or
/// stable once the feature lands).
///
/// See `docs/process/backlog.md` (`OOM`) for the recorded gap.
pub(super) fn install_oom_hook(
    path: Option<&std::path::Path>,
    dump_seconds: Option<u64>,
    format: dreamvm_config::CrashdumpFormat,
) {
    // Store the path (written once; OnceLock ignores subsequent set calls if
    // already initialised, which is the safe behaviour in tests that call this
    // function multiple times).
    if let Some(p) = path {
        let _ = OOM_CRASHDUMP_PATH.set(p.to_string_lossy().into_owned());
    }
    if let Some(s) = dump_seconds {
        OOM_DUMP_SECONDS.store(s, std::sync::atomic::Ordering::Release);
    }
    // Encode the format as a u8: 0 = Both, 1 = Cbor, 2 = Text.
    let fmt_byte: u8 = match format {
        dreamvm_config::CrashdumpFormat::Both => 0,
        dreamvm_config::CrashdumpFormat::Cbor => 1,
        dreamvm_config::CrashdumpFormat::Text => 2,
    };
    OOM_DUMP_FORMAT.store(fmt_byte, std::sync::atomic::Ordering::Release);

    #[cfg(feature = "oom-hook")]
    {
        std::alloc::set_alloc_error_hook(oom_hook_fn);
    }

    #[cfg(not(feature = "oom-hook"))]
    {
        // Stable Rust: the hook API is unstable. Log a note at trace level so
        // a curious operator can see the gap without alarming normal deployments.
        tracing::trace!(
            "OOM crashdump hook not installed (requires `oom-hook` feature + nightly Rust \
             or stable once rust-lang/rust#51245 lands); OOM will abort without a crashdump"
        );
    }
}

/// The bare-function OOM hook body.
///
/// Called by the allocator on allocation failure BEFORE abort(). Must not
/// assume the heap is usable; best-effort write to stderr and crashdump.
///
/// Only compiled when the `oom-hook` feature is enabled (requires the
/// `alloc_error_hook` nightly feature).
#[cfg(feature = "oom-hook")]
fn oom_hook_fn(layout: std::alloc::Layout) {
    use std::io::Write;
    // Best-effort stderr write. `write!` to stderr does not allocate for
    // short literal formats; the format string is a fixed byte slice.
    let _ = write!(
        std::io::stderr(),
        "dreamvm daemon: VM aborted: out of memory; \
         layout=size:{} align:{}\n",
        layout.size(),
        layout.align()
    );

    // Read the path from the process-global OnceLock (written once at startup).
    let path: Option<&std::path::Path> = OOM_CRASHDUMP_PATH
        .get()
        .map(|s| std::path::Path::new(s.as_str()));
    let dump_seconds_raw = OOM_DUMP_SECONDS.load(std::sync::atomic::Ordering::Acquire);
    let dump_seconds = if dump_seconds_raw == 0 {
        None
    } else {
        Some(dump_seconds_raw)
    };
    let dump_format = match OOM_DUMP_FORMAT.load(std::sync::atomic::Ordering::Acquire) {
        1 => dreamvm_config::CrashdumpFormat::Cbor,
        2 => dreamvm_config::CrashdumpFormat::Text,
        _ => dreamvm_config::CrashdumpFormat::Both,
    };

    // Best-effort crashdump (ring-buffer only; scheduler/node not accessible).
    write_crashdump_now(
        "VM aborted: out of memory",
        None, // cooperative capture may allocate and is not OOM-safe
        None, // node not safely accessible from OOM hook
        None, // no allocation-safe VM backend handle is available here
        path,
        dump_seconds,
        dump_format,
    );

    // Panic: this triggers the existing panic hook (which also writes a
    // crashdump) and propagates to abort(). std calls abort() after the
    // hook regardless of whether it panics or returns.
    panic!(
        "VM aborted: out of memory (size={}, align={})",
        layout.size(),
        layout.align()
    );
}

// ---------------------------------------------------------------------------
// Crashdump capture helper
// ---------------------------------------------------------------------------

/// The daemon panic hook's P6 / P5 gate, factored out so it is unit-testable.
///
/// Returns `None` when the panic is about to be caught + isolated by a
/// synchronous native dispatch `catch_unwind` -- a `#[bif]` body or
/// `RustProcessHost::drive`, which hold a `dreamvm_resources::CaughtDispatch`
/// guard on the panicking thread. The hook then does nothing: no crash dump, no
/// stderr banner, no tty reset. This is P6: a caught + isolated panic must not
/// overwrite the crash dump or spam a PANIC banner meant for a genuine VM crash.
///
/// Returns `Some(reason)` for a genuine uncaught crash. On that real-crash path a
/// backtrace is *force*-captured (P5, `dreamvm_logging::capture_crash_backtrace`
/// gated on `!in_caught_dispatch()`, which is always `true` here) and appended to
/// the reason, so the operator gets a stack trace in the dump and on stderr.
///
/// The production hook and its test both call this, so the test exercises the
/// real gate rather than a copy.
pub(super) fn daemon_crash_reason(payload: &str) -> Option<String> {
    // P6.
    if dreamvm_resources::in_caught_dispatch() {
        return None;
    }
    // P5: force a backtrace only on the genuine crash path.
    let reason =
        match dreamvm_logging::capture_crash_backtrace(!dreamvm_resources::in_caught_dispatch()) {
            Some(backtrace) => format!("Rust panic: {payload}\n{backtrace}"),
            None => format!("Rust panic: {payload}"),
        };
    Some(reason)
}

/// Return OTP's `Calling Thread` label for the thread performing capture.
///
/// DREAM's runtime owners name scheduler threads consistently. Translate those
/// names to OTP's `scheduler:N` form and retain any other host thread name as
/// observed. An unnamed thread falls back to Rust's real thread id rather than
/// pretending the primary scheduler caused the dump.
pub(super) fn crashdump_calling_thread() -> String {
    let current = std::thread::current();
    match current.name() {
        Some("dreamvm-scheduler") => "scheduler:1".to_string(),
        Some(name) => name
            .strip_prefix("dreamvm-scheduler-")
            .and_then(|suffix| suffix.parse::<u32>().ok())
            .filter(|id| *id > 0)
            .map(|id| format!("scheduler:{id}"))
            .unwrap_or_else(|| name.to_string()),
        None => format!("{:?}", current.id()),
    }
}

/// Write a crashdump to the path resolved from `ERL_CRASH_DUMP` / `dream.toml
/// [crashdump] path` / the default `erl_crash.dump`.
///
/// Called from:
/// - The SIGUSR1 handler (live-diagnosis dump without stopping the VM).
/// - The panic hook (dump-on-Rust-panic).
///
/// The `slogan` describes the reason (e.g. `"Received SIGUSR1"`,
/// `"Rust panic"`). The cooperative `crashdump_handle` is optional because a
/// very early fault may happen before VM construction. The `node` argument is
/// also optional: a None means distribution state is unavailable.
///
/// `format` controls which file(s) are written:
///
/// - [`CrashdumpFormat::Cbor`]: write only the DREAM CBOR dump at `path`.
/// - [`CrashdumpFormat::Text`]: write only the OTP-compatible text dump at
///   `erl_crash.dump` (same directory as `path`, or cwd for the default).
///   The text file name is always `erl_crash.dump`; `crashdump_viewer`
///   expects this name by convention.
/// - [`CrashdumpFormat::Both`] (the default): write both side-by-side.
///
/// `erl_crash_dump_seconds` caps the write budget. `0` means uncapped
/// (the OTP default is 30 seconds; `0` in DREAM's env-rung means "no cap"
/// per OTP's `ERL_CRASH_DUMP_SECONDS=0` -> infinite). When `> 0`, the write
/// is abandoned after that many seconds (a hard truncation like OTP's
/// SIGALRM approach) -- implemented here as a blocking write within a
/// tokio-free context, so we use a `std::time` deadline check between
/// operations rather than a signal-based alarm.
///
/// # Safety
///
/// This is not invoked from an OS signal handler directly. SIGUSR1 is converted
/// into a Tokio task wakeup first; panic capture calls it on the panicking
/// thread. Capture and encoding allocate, so the allocator-error hook retains
/// its smaller ring-only path.
pub(crate) fn write_crashdump_now(
    slogan: &str,
    crashdump_handle: Option<&dreamvm_sched::CrashDumpHandle>,
    node: Option<&dreamvm_node::DreamNode>,
    logging_backend: Option<&dreamvm_logging::Backend>,
    crashdump_path: Option<&std::path::Path>,
    erl_crash_dump_seconds: Option<u64>,
    format: dreamvm_config::CrashdumpFormat,
) {
    let deadline = erl_crash_dump_seconds.and_then(|s| {
        if s == 0 {
            None
        } else {
            Some(std::time::Instant::now() + std::time::Duration::from_secs(s))
        }
    });

    // Resolve the requested output path: env rung beats dream.toml rung beats
    // the OTP-compatible default.
    let requested_path: std::path::PathBuf = std::env::var("ERL_CRASH_DUMP")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(|| crashdump_path.map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("erl_crash.dump"));

    // Derive the OTP text path: always named `erl_crash.dump` in the same
    // directory as the requested file. In `Both` mode, disambiguate a requested
    // `erl_crash.dump` path by adding `.cbor` to the CBOR file. Without this,
    // the second write silently overwrites the text dump produced by the first.
    let text_path: std::path::PathBuf = requested_path
        .parent()
        .map(|dir| dir.join("erl_crash.dump"))
        .unwrap_or_else(|| std::path::PathBuf::from("erl_crash.dump"));
    let cbor_path = if format.write_text() && format.write_cbor() && requested_path == text_path {
        let mut name = requested_path.as_os_str().to_os_string();
        name.push(".cbor");
        std::path::PathBuf::from(name)
    } else {
        requested_path
    };

    // Timestamp (ISO-8601-ish; no external time crate needed).
    let created = {
        use std::time::{SystemTime, UNIX_EPOCH};
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("{secs}")
    };

    let mut dump = dreamvm_logging::CrashDump::new(
        slogan,
        created,
        format!("DREAM {} [dream-vm] [64-bit]", env!("CARGO_PKG_VERSION")),
    );
    dump.triggering_thread = Some(crashdump_calling_thread());

    // Recent logs belong to the explicitly selected VM. A host-only crash
    // before scheduler construction has no VM ring to capture.
    if let Some(backend) = logging_backend {
        dump.capture_recent_log_from(backend);
    }

    // Native build manifest (E3 crash forensics): fold dreamvm:build_info/0 into
    // the dump so the fault report is self-describing about its native surface.
    // The registry lives at layer 5 and is reachable here (not from
    // dreamvm-logging), so the section is populated at the capture site like
    // every other. A plain downloadable binary reports `generated => false`.
    dump.build_info = Some(match dreamvm_resources::build_info() {
        Some(bi) => dreamvm_logging::crashdump::BuildInfoSection {
            generated: true,
            runtime_profile: Some(bi.runtime_profile.clone()),
            otp_archive_sha256: bi.otp_archive_sha256.clone(),
            elixir_archive_sha256: bi.elixir_archive_sha256.clone(),
            rust_target: Some(bi.rust_target.clone()),
            manifest_sha256: Some(bi.manifest_sha256.clone()),
            lockfile_sha256: Some(bi.lockfile_sha256.clone()),
            applications: bi
                .applications
                .iter()
                .map(
                    |application| dreamvm_logging::crashdump::ApplicationBuildEntry {
                        name: application.name.clone(),
                        version: application.version.clone(),
                        sha256: application.sha256.clone(),
                    },
                )
                .collect(),
            application_bundle_sha256: bi.application_bundle_sha256.clone(),
            natives: bi
                .natives
                .iter()
                .map(|nc| dreamvm_logging::crashdump::NativeCrateEntry {
                    name: nc.name.clone(),
                    source: nc.source.clone(),
                    rustler_shim: nc.rustler_shim,
                })
                .collect(),
        },
        None => dreamvm_logging::crashdump::BuildInfoSection {
            generated: false,
            runtime_profile: None,
            otp_archive_sha256: None,
            elixir_archive_sha256: None,
            rust_target: None,
            manifest_sha256: None,
            lockfile_sha256: None,
            applications: Vec::new(),
            application_bundle_sha256: None,
            natives: Vec::new(),
        },
    });

    // Check deadline before heavier introspection.
    if deadline
        .map(|d| std::time::Instant::now() >= d)
        .unwrap_or(false)
    {
        eprintln!("dreamvm: ERL_CRASH_DUMP_SECONDS budget expired before process snapshot");
    } else if let Some(handle) = crashdump_handle {
        let faulting_scheduler = dump
            .triggering_thread
            .as_deref()
            .and_then(|thread| thread.strip_prefix("scheduler:"))
            .and_then(|id| id.parse().ok());
        handle.fill_crashdump(&mut dump, deadline, faulting_scheduler);
    }

    // Node / distribution section.
    if deadline
        .map(|d| std::time::Instant::now() >= d)
        .unwrap_or(false)
    {
        eprintln!("dreamvm: ERL_CRASH_DUMP_SECONDS budget expired before node snapshot");
    } else if let Some(n) = node {
        let (name, creation, peers) = n.node_crashdump_info();
        dump.node = Some(dreamvm_logging::crashdump::NodeInfo {
            name,
            creation,
            peers: peers
                .into_iter()
                .map(
                    |(pname, vis, pcreation)| dreamvm_logging::crashdump::PeerInfo {
                        name: pname,
                        visibility: vis,
                        creation: pcreation,
                    },
                )
                .collect(),
        });
    }

    // --- OTP text emit ---
    // In `Both` mode the paths above are guaranteed to be distinct.
    if format.write_text() {
        match std::fs::File::create(&text_path) {
            Ok(file) => {
                let mut w = std::io::BufWriter::new(file);
                match dreamvm_logging::emit_text(&dump, &mut w) {
                    Ok(()) => eprintln!(
                        "dreamvm: OTP text crashdump written to {}",
                        text_path.display()
                    ),
                    Err(e) => eprintln!("dreamvm: OTP text crashdump write failed: {e}"),
                }
            }
            Err(e) => eprintln!(
                "dreamvm: cannot create OTP text crashdump {}: {e}",
                text_path.display()
            ),
        }
    }

    // --- CBOR emit ---
    if format.write_cbor() {
        let file = match std::fs::File::create(&cbor_path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!(
                    "dreamvm: cannot create CBOR crashdump {}: {e}",
                    cbor_path.display()
                );
                return;
            }
        };
        match dreamvm_logging::write_crashdump(&dump, std::io::BufWriter::new(file)) {
            Ok(()) => eprintln!(
                "dreamvm: CBOR crashdump written to {} ({} processes, {} ETS tables)",
                cbor_path.display(),
                dump.processes.len(),
                dump.ets_tables.len()
            ),
            Err(e) => eprintln!("dreamvm: CBOR crashdump write failed: {e}"),
        }
    }
}

// ---------------------------------------------------------------------------
// SIGUSR1 / SIGUSR2 / SIGHUP signal handling
// ---------------------------------------------------------------------------

/// Reopen stderr (fd 2) on the same path it currently points to.
///
/// This is the SIGHUP log-fd reopen operation for the "rename-and-create"
/// logrotate strategy. When logrotate renames `/var/log/dream.log` and creates
/// a fresh file at the same path, the daemon's open fd 2 still refers to the
/// renamed (old) inode. On SIGHUP the daemon must:
///
/// 1. Resolve the current path of fd 2 via `/proc/self/fd/2` (Linux).
/// 2. Open that path afresh (`O_WRONLY | O_CREAT | O_APPEND`).
/// 3. `dup2(2)` the new fd onto fd 2 so every existing `eprintln!` /
///    `tracing` write goes to the new inode without any subscriber rebuild.
///
/// ## Platform behaviour
///
/// - **Linux**: full fd reopen via `/proc/self/fd/2` symlink resolution +
///   `rustix::stdio::dup2_stderr`. Returns `Ok(true)` on success.
/// - **Other Unix**: flush-only (the `/proc` symlink is Linux-specific).
///   Returns `Ok(false)` to signal that the reopen was not performed.
///
/// ## Fallbacks
///
/// - fd 2 is a terminal or pipe (not a file): flush-only, returns `Ok(false)`.
/// - The resolved path cannot be opened (e.g. logrotate has not yet created
///   the new file): returns `Err(e)` -- the caller logs the error and
///   continues; the old fd remains open and the daemon keeps writing to the
///   renamed file until the next SIGHUP.
///
/// ## OTP comparison
///
/// OTP does not have an equivalent -- `logger_disk_log_h` implements its own
/// in-process rotation. This is a DREAM-side operator UX feature for standard
/// Unix logrotate deployments.
#[cfg(unix)]
pub(super) fn reopen_stderr_log_fd() -> std::io::Result<bool> {
    use rustix::fs::{Mode, OFlags, open};
    use rustix::stdio::dup2_stderr;

    // Resolve the current path of fd 2 via /proc/self/fd/2 (Linux only).
    #[cfg(target_os = "linux")]
    let log_path = {
        let link = std::fs::read_link("/proc/self/fd/2")?;
        // /proc/self/fd/2 points to "socket:[12345]" or "pipe:[12345]" for
        // non-file fds. Only proceed if the path looks like an absolute file.
        if !link.is_absolute() {
            return Ok(false);
        }
        // Also skip if the path starts with "socket:" or "pipe:" (non-file).
        let s = link.to_string_lossy();
        if s.starts_with("socket:") || s.starts_with("pipe:") || s.starts_with("anon_inode:") {
            return Ok(false);
        }
        link
    };
    #[cfg(not(target_os = "linux"))]
    {
        // /proc/self/fd/2 is Linux-specific; other Unix platforms fall through
        // to flush-only. (macOS has /dev/fd/2 but it aliases stdin/stdout/stderr
        // and cannot be used to resolve the underlying path.)
        return Ok(false);
    }

    // Flush stderr before swapping the fd so any buffered output lands on the
    // old file, not lost.
    {
        use std::io::Write as _;
        let _ = std::io::stderr().flush();
    }

    // Open the new file at the resolved path. logrotate has already created
    // the fresh file at this point (it runs `create` before sending SIGHUP).
    let new_fd = open(
        log_path.as_os_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND,
        Mode::from_raw_mode(0o644),
    )?;

    // dup2 the new fd onto fd 2. After this call, fd 2 refers to the new
    // inode. The old fd (new_fd) is dropped here, closing it -- the kernel
    // keeps the new inode open via fd 2.
    dup2_stderr(new_fd).map_err(std::io::Error::from)?;

    Ok(true)
}

/// Install OS-level signal handlers for the daemon's lifetime.
///
/// Called once after the scheduler is up but before the drive loop. Spawns
/// background tokio tasks that handle:
///
/// - **SIGUSR1** -- write a crashdump to `$ERL_CRASH_DUMP` without stopping
///   the VM. Each scheduler contributes from an ownership-safe slot boundary.
///   The capture is best-effort rather than stop-the-world: a scheduler that
///   cannot respond before the deadline is omitted.
///
/// - **SIGUSR2** -- the `heart` binary uses SIGUSR2 for VM communication
///   (`erts/emulator/sys/unix/sys.c`, `os_signal_handler`: sets
///   `SIGFLG_USR2`). DREAM has no `heart` support, so the signal is logged
///   and ignored. Installing a no-op handler rather than leaving the default
///   disposition keeps SIGUSR2 from terminating the process.
///
/// - **SIGHUP** -- `logrotate postrotate` sends SIGHUP to ask the process to
///   reopen its log file. DREAM implements full fd reopen for the common
///   "rename-and-create" rotation strategy: on SIGHUP the daemon resolves
///   the current path of fd 2 via `/proc/self/fd/2`, opens a fresh fd on
///   that path, and `dup2`s it onto fd 2 so all existing writers see the
///   new inode with no subscriber rebuild. See [`reopen_stderr_log_fd`] for
///   details. `copytruncate` and systemd journal remain supported too.
#[cfg(unix)]
pub(crate) fn install_signal_handlers(
    crashdump_path: Option<std::path::PathBuf>,
    erl_crash_dump_seconds: Option<u64>,
    crashdump_format: dreamvm_config::CrashdumpFormat,
    logging_backend: Arc<dreamvm_logging::Backend>,
    crashdump_handle: dreamvm_sched::CrashDumpHandle,
) {
    use tokio::signal::unix::{SignalKind, signal};

    // SIGUSR1: live crashdump without stopping.
    let path_usr1 = crashdump_path.clone();
    let secs_usr1 = erl_crash_dump_seconds;
    spawn_daemon_future(async move {
        let mut stream = match signal(SignalKind::user_defined1()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGUSR1 handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            tracing::info!("SIGUSR1 received -- writing crashdump (no VM stop)");
            // Scheduler-local sections are requested through the cooperative
            // owner lane. Shared registries are read without waiting on their
            // locks, so live diagnosis cannot wedge the VM.
            write_crashdump_now(
                "Received SIGUSR1",
                Some(&crashdump_handle),
                None, // node similarly
                Some(&logging_backend),
                path_usr1.as_deref(),
                secs_usr1,
                crashdump_format,
            );
        }
    });

    // SIGUSR2: heart protocol noop.
    spawn_daemon_future(async move {
        let mut stream = match signal(SignalKind::user_defined2()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGUSR2 handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            // OTP uses SIGUSR2 for the heart keep-alive protocol
            // (erts/emulator/sys/unix/sys.c: SIGFLG_USR2 -> heart_cmd).
            // DREAM does not implement heart(1) yet; log and ignore.
            // TODO(v0.6): wire the heart protocol when heart support lands.
            tracing::info!(
                "SIGUSR2 received (heart protocol signal) -- \
                 heart is not supported, ignoring"
            );
        }
    });

    // SIGHUP: log-file fd reopen for logrotate rename-and-create.
    spawn_daemon_future(async move {
        let mut stream = match signal(SignalKind::hangup()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGHUP handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            // Full fd reopen for the "rename-and-create" logrotate strategy:
            // logrotate renames the old log file and creates a fresh one at
            // the same path, then sends SIGHUP. reopen_stderr_log_fd() resolves
            // the path of fd 2 via /proc/self/fd/2, opens the new file, and
            // dup2s it onto fd 2 so tracing/eprintln! writes go to the new
            // inode immediately. copytruncate and systemd journal are also
            // supported (no reopen needed for either).
            match reopen_stderr_log_fd() {
                Ok(true) => {
                    tracing::info!(
                        "SIGHUP received -- stderr fd reopened on new log file \
                         (rename-and-create logrotate)"
                    );
                }
                Ok(false) => {
                    // fd 2 is not a regular file (terminal, pipe, socket) or we
                    // are not on Linux: flush only.
                    let _ = {
                        use std::io::Write as _;
                        std::io::stderr().flush()
                    };
                    tracing::info!(
                        "SIGHUP received -- stderr flushed; \
                         fd reopen skipped (fd 2 is not a named file, \
                         or not on Linux)"
                    );
                }
                Err(e) => {
                    // Reopen failed (e.g. logrotate's new file not yet
                    // created, permissions changed). Keep the old fd open
                    // and warn; the daemon continues writing to the renamed
                    // file until the next SIGHUP.
                    tracing::warn!(
                        "SIGHUP received -- stderr fd reopen failed: {e}; \
                         continuing on old fd"
                    );
                }
            }
        }
    });
}

/// No-op stub on non-unix platforms.
#[cfg(not(unix))]
pub(crate) fn install_signal_handlers(
    _crashdump_path: Option<std::path::PathBuf>,
    _erl_crash_dump_seconds: Option<u64>,
    _crashdump_format: dreamvm_config::CrashdumpFormat,
    _logging_backend: Arc<dreamvm_logging::Backend>,
    _crashdump_handle: dreamvm_sched::CrashDumpHandle,
) {
}

// ---------------------------------------------------------------------------
// sd_notify / NOTIFY_SOCKET readiness signal
// ---------------------------------------------------------------------------

/// Send a single `sd_notify(3)` datagram to the Unix socket named by
/// `socket_path` (the resolved value of `$NOTIFY_SOCKET`).
///
/// Returns silently on success or transport error (no-op semantics: a daemon
/// not running under systemd must never fail to start or stop because
/// `sd_notify` could not connect).
///
/// This is the shared low-level send primitive; callers resolve the socket
/// path from `$NOTIFY_SOCKET` and dispatch the right payload (`READY=1\n`,
/// `STOPPING=1\n`, etc.).
///
/// # Why a helper (not inlined)
///
/// Extracting the send step makes the protocol layer unit-testable without
/// unsafe env-var manipulation: tests pass a known socket path directly,
/// avoiding the Rust 2024 `unsafe { set_var }` requirement.
#[cfg(unix)]
pub(super) fn sd_notify_send(socket_path: &str, payload: &[u8], label: &str) {
    use std::os::unix::net::UnixDatagram;

    let sock = match UnixDatagram::unbound() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("sd_notify: cannot create Unix datagram socket: {e}");
            return;
        }
    };
    let result = if let Some(name) = socket_path.strip_prefix('@') {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;

            std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())
                .and_then(|address| sock.send_to_addr(payload, &address))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = name;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "abstract Unix sockets are only available on Linux",
            ))
        }
    } else {
        sock.send_to(payload, socket_path)
    };

    match result {
        Ok(_) => tracing::info!("sd_notify: {label} sent to {socket_path}"),
        Err(e) => tracing::warn!("sd_notify: send to {socket_path} failed: {e}"),
    }
}

/// Emit `READY=1` on `$NOTIFY_SOCKET` (systemd `sd_notify(3)` protocol).
///
/// Called once after OTP boot completes and all start_apps have started.
/// Required for `Type=notify` systemd units. The HTTP readiness probe changes
/// state at the same point through its own [`ReadyFlag`].
///
/// If `NOTIFY_SOCKET` is unset or the send fails, the call is a silent no-op
/// (a daemon not running under systemd must not fail to start because
/// `sd_notify` could not connect).
///
/// ## Wire protocol
///
/// `sd_notify(3)` sends a datagram to the Unix socket path in
/// `NOTIFY_SOCKET`. The payload is a newline-separated list of variable
/// assignments. `READY=1` tells systemd the service is fully initialised.
///
/// We implement this directly (no external `sd-notify` crate) to keep the
/// dep surface minimal: it is 10 lines of stdlib code.
///
/// ## Reference
///
/// `man 3 sd_notify` (systemd.io) -- the `READY=1` notification.
pub(crate) fn sd_notify_ready() {
    #[cfg(unix)]
    {
        let socket_path = match std::env::var("NOTIFY_SOCKET") {
            Ok(p) if !p.is_empty() => p,
            _ => return, // not under systemd
        };
        sd_notify_send(&socket_path, b"READY=1\n", "READY=1");
    }
    #[cfg(not(unix))]
    {
        // No NOTIFY_SOCKET on non-unix; silent no-op.
    }
}

/// Emit `STOPPING=1` on `$NOTIFY_SOCKET` (systemd `sd_notify(3)` protocol).
///
/// Called when the daemon begins its graceful shutdown sequence, before the
/// `-shutdown_time` grace period starts.  Required by `Type=notify` systemd
/// units so systemd records the pre-stop state and can enforce its own
/// `TimeoutStopSec`.
///
/// If `NOTIFY_SOCKET` is unset or the send fails, the call is a silent no-op
/// (a daemon not running under systemd must not fail to shut down because
/// `sd_notify` could not connect).
///
/// ## Reference
///
/// `man 3 sd_notify` (systemd.io) -- the `STOPPING=1` notification.
/// `man 5 systemd.service` -- `Type=notify` + `TimeoutStopSec`.
pub(crate) fn sd_notify_stopping() {
    #[cfg(unix)]
    {
        let socket_path = match std::env::var("NOTIFY_SOCKET") {
            Ok(p) if !p.is_empty() => p,
            _ => return, // not under systemd
        };
        sd_notify_send(&socket_path, b"STOPPING=1\n", "STOPPING=1");
    }
    #[cfg(not(unix))]
    {
        // No NOTIFY_SOCKET on non-unix; silent no-op.
    }
}
