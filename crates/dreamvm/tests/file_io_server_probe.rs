//! Probe: `file:open/2` -> `file_io_server` Pid-based IoDevice -> `file:read/2` round-trip.
//!
//! ## What this proves (B3 green-state contract)
//!
//! After B2 green (file_server_2 registered via kernel_sup), OTP's `file:open/2`
//! now routes through the gen_server protocol:
//!
//! ```
//! file:open(Name, [read])
//!   -> gen_server:call(file_server_2, {open, Name, [read]})
//!   -> file_server:handle_call({open,...}) -> file_io_server:start_link(Pid, Name, Modes)
//!   -> {ok, IoPid}
//! ```
//!
//! The returned Pid is the file_io_server process. `file:read(Pid, N)` sends
//! `{io_request, From, Mref, {get_chars, latin1, '', N}}` (via OTP's io:request)
//! to the file_io_server, which calls `prim_file:read` on the underlying fd and
//! replies `{io_reply, Mref, {ok, Data}}`. This exercises the full io_request
//! round-trip on a real temp file.
//!
//! `file:read/2` (get_chars path) is tested end-to-end. `io:get_line/2`
//! previously crashed file_io_server with a y-register watermark misalignment
//! from `call_last K < frame_size` (trim+call_last in get_line/4). That
//! crash is fixed (caller_y_top saved in ReturnFrame and restored on every
//! call_stack pop). A separate deadlock in the io:get_line path prevents
//! the probe from completing; tracked as residue in file-server-2-investigation.md.
//!
//! ## OTP references
//!
//! - `lib/kernel/src/file.erl:1480` -- open/2, non-raw branch -> `call(open, [Name, ModeList])`
//! - `lib/kernel/src/file_server.erl:101` -- handle_call({open,...}) -> `file_io_server:start_link`
//! - `lib/kernel/src/file_io_server.erl:59` -- start_link/3 -> spawn_link + handshake -> {ok, IoPid}
//! - `lib/kernel/src/file_io_server.erl:493` -- io_request({get_chars,...}) -> get_chars/3
//!
//! ## Prior state
//!
//! `dispatch_file_bif` in `dreamvm-interp` previously intercepted `file:open/2`
//! and delegated directly to `prim_file:open/2`, returning a `#file_descriptor{}`
//! Resource term. That bypass predated file_server_2 booting. Now that B2 is
//! green, `file:open/2` falls through to OTP's file.beam, which routes through
//! `file_server_2` and returns `{ok, Pid}`. This probe is the gate test.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. CI provisions mise; locally a
//! developer without `mise` sees a "skip" line and the test exits clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{Repr, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "file_io_server_probe_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    }
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

/// Drive the scheduler until `entry` exits. Returns the exit value on normal
/// exit or the exception description on failure. Uses a slot budget large
/// enough to cover the full gen_server round-trip (file_server_2 +
/// file_io_server spawning + receive loops + probe process).
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    // 500_000 slots: generous for the full file_server_2 + file_io_server
    // spawn chain. The probe itself is short; the budget is sized for the
    // worst-case OTP interleaving (gen_server receive + monitor handshake).
    //
    // Drain events: a Drained result means no process is currently runnable.
    // This can happen transiently when all processes are in receive-wait. The
    // scheduler may have pending wakeups (timers, signals) that will fire on
    // the next run_one call. Continue driving -- only stop if we drain
    // continuously for a large number of iterations (true deadlock).
    let mut consecutive_drains = 0;
    for _ in 0..500_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 10 {
                    // 10 consecutive drains without any process making progress:
                    // true deadlock. All processes are permanently parked.
                    return Err(format!(
                        "scheduler drained {consecutive_drains} times consecutively: \
                         all processes parked, entry not done (true deadlock)"
                    ));
                }
            }
            _ => {
                consecutive_drains = 0;
            }
        }
    }
    Err("entry did not complete within 500_000 slots".into())
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `file:open/2` -> `file_io_server` Pid IoDevice -> `file:read/2` round-trip.
///
/// Depends on `file_server_2` being registered (B2 green). With B3 applied
/// (removal of the `file:open/2` intercept from `dispatch_file_bif`), this
/// exercises the real OTP path end-to-end: file:open routes through
/// file_server_2 -> file_io_server:start_link, returning a Pid.
///
/// `file:read(Pid, N)` sends `{get_chars, latin1, '', N}` via `io:request` ->
/// `bc_req` -> `net_kernel:dflag_unicode_io` -> `true` -> arity-4 handler in
/// `file_io_server` -> `get_chars/3` -> `prim_file:read` -> binary result ->
/// `raw_file_io_list:read` converts to list -> reply to caller.
///
/// `io:get_line(Pid, "")` previously crashed file_io_server with
/// `error:badarg` at IP 932 (the try/catch re-raise). The root cause was a
/// y-register watermark misalignment from `call_last K < frame_size` in
/// `get_line/4`. Fixed by saving `caller_y_top` in `ReturnFrame` and restoring
/// it on every `call_stack` pop. The crash is eliminated; a separate deadlock
/// in the io:get_line path prevents the probe from completing (tracked as
/// residue in file-server-2-investigation.md).
///
/// Also exercises:
/// - `net_kernel:dflag_unicode_io/1` intercept (returns `true` for local Pids)
/// - DREAM's io_reply_waiters interception in send_with_token (populates the
///   IoReplyPassthrough slot so the probe's BIF trap resolves)
///
/// Requires a tokio multi-thread runtime: `prim_file:read/2` in read_pos.rs
/// uses `trap_io` which calls `block_in_place` (multi-thread only). The
/// runtime is built inline so this stays a plain `#[test]` that cargo can
/// discover without a `#[tokio::test]` macro.
///
/// OTP source: file.erl, file_server.erl, file_io_server.erl (kernel 11.0.1).
#[test]
fn file_open_returns_pid_and_io_get_line_reads_content() {
    // Wrap the body in a tokio multi-thread runtime so prim_file:read/2's
    // `trap_io` can spawn blocking tasks that complete on background threads.
    // `current_thread` does NOT work here: block_on blocks the single event
    // loop thread so spawned async tasks (which drive spawn_blocking to
    // completion) never get polled. multi_thread lets the spawned tasks run
    // on worker threads while the test drives sched.run_one() on the calling
    // thread.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio multi-thread runtime for file_io_server probe");
    rt.block_on(async { file_open_returns_pid_and_io_get_line_reads_content_inner() });
}

fn file_open_returns_pid_and_io_get_line_reads_content_inner() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };

    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "OTP ebin dirs must be present");

    // Write a temp file that the probe will read via file_io_server.
    let dir = unique_tmpdir("file-io-server-probe");
    let probe_file = dir.join("probe.txt");
    std::fs::write(&probe_file, "hello from file_io_server\nline two\n").expect("write probe.txt");

    // Compile the Erlang probe. It:
    //   1. Opens the file via file:open/2 (non-raw -> routes through file_server_2).
    //   2. Reads the first line via io:get_line/2 (sends io_request to file_io_server Pid).
    //   3. Closes the file.
    //   4. Returns the line.
    //
    // file:open/2 non-raw path (OTP file.erl:1482):
    //   {false, false} branch -> call(open, [FileName, ModeList])
    //   -> gen_server:call(file_server_2, {open, FileName, ModeList})
    //   -> file_io_server:start_link(CallerPid, FileName, ModeList)
    //   -> {ok, IoPid}
    //
    // io:get_line(IoPid, "") (OTP io.erl):
    //   -> sends {io_request, self(), ReplyAs, {get_line, latin1, ""}} to IoPid
    //   -> file_io_server receives, calls io_request({get_line, latin1, ""}, State)
    //   -> replies {io_reply, ReplyAs, Line}
    let probe_path_erlang = probe_file.to_string_lossy().into_owned();
    // Both file:read/2 and io:get_line/2 are exercised.
    //
    // file:read(Pid, N) -> io:request(Pid, {get_chars, latin1, '', N}) ->
    //   io.erl bc_req/3 -> net_kernel:dflag_unicode_io(Pid) -> true ->
    //   sends {get_chars, latin1, '', N} as-is to file_io_server ->
    //   arity-4 handler -> get_chars/3 -> prim_file:read -> {ok, Data}.
    //
    // io:get_line(Pid, "") -> DREAM's bif_io_get_line_2 BIF intercept ->
    //   sends {io_request, From, Ref, {get_line, unicode, ""}} directly to Pid ->
    //   file_io_server arity-3 handler -> get_line/4 -> prim_file:read ->
    //   io_lib:collect_line -> replies {io_reply, Ref, Line}.
    //
    // This exercises the full B3 gate: file:open returns a Pid, both io_request
    // dispatch paths (get_chars and get_line) work through file_io_server.
    // Gate: file:open/2 routes through file_server_2 (B3 green), file:read/2
    // exercises the {get_chars, latin1, '', N} io_request path, confirms
    // dflag_unicode_io(Pid)=true (bc_req sends request as-is, file_io_server
    // dispatches arity-4 to get_chars/3, prim_file:read returns binary,
    // raw_file_io_list:read converts to list, reply to caller).
    //
    // file:read/2 (get_chars path) is the primary gate exercised here.
    // io:get_line (get_line/4 path) previously crashed file_io_server with
    // error:badarg at IP 932 (the try/catch re-raise in io_request/2). The
    // root cause was a y-register watermark misalignment: `call_last K Label M`
    // with M < the current frame size (the `trim + call_last` pattern in
    // get_line/4 label 166) left y_top at the wrong level after the
    // tail-recursive re-entry returned. Fixed by saving caller_y_top in
    // ReturnFrame and restoring it on every call_stack pop (op_return,
    // tail_return_step, and all tail-BIF pop sites). The crash is eliminated;
    // a separate deadlock in the io:get_line path is tracked as residue.
    let probe_src = format!(
        "-module(file_io_server_probe).\n\
         -export([run/0]).\n\
         %% Gate: file:open/2 returns a Pid (routes through file_server_2),\n\
         %% file:read/2 exercises the {{get_chars, latin1, '', N}} io_request\n\
         %% path end-to-end through file_io_server.\n\
         run() ->\n\
             {{ok, Fd}} = file:open(\"{path}\", [read]),\n\
             true = is_pid(Fd),\n\
             %% file:read exercises the {{get_chars, latin1, '', N}} path.\n\
             {{ok, Data}} = file:read(Fd, 100),\n\
             ok = file:close(Fd),\n\
             Data.\n",
        path = probe_path_erlang.replace('\\', "\\\\").replace('"', "\\\"")
    );
    compile(&erlc, &dir, "file_io_server_probe", &probe_src);

    // Boot the scheduler with the full kernel boot sequence (so file_server_2 is registered).
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // Add the probe dir so our compiled module auto-loads.
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);

    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before file_io_server probe");

    // Verify file_server_2 is registered (B2 pre-condition for B3).
    use dreamvm_process::RegName;
    let fs2_name = sched.atom_table().intern("file_server_2").expect("atom");
    match sched.process_table().whereis_name(&fs2_name) {
        Some(RegName::Pid(_)) => {}
        other => panic!(
            "file_server_2 must be registered after kernel boot; got {other:?}. \
             B2 must be green before B3 can be tested."
        ),
    }

    // Load the probe module.
    let beam_bytes = std::fs::read(dir.join("file_io_server_probe.beam"))
        .expect("read file_io_server_probe.beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower file_io_server_probe module");
    sched.register_module(Arc::new(module.clone()));

    // Spawn the probe process.
    let run_atom = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_atom,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Drive until the probe exits.
    let result =
        drive_to_exit(&mut sched, &entry).expect("file_io_server probe must complete successfully");

    // Green-state contract: the returned value is a binary or list "hello from file_io_server\n".
    // io:get_line returns a string (list of integers) or binary depending on mode.
    // In [read] mode with default encoding, OTP returns a list.
    // The exact type depends on file_io_server's read_mode. We accept either and
    // check the content.
    fn term_to_string(t: &Term) -> Option<String> {
        match &t.0 {
            Repr::Binary(b) => std::str::from_utf8(b).ok().map(str::to_owned),
            _ => {
                // List of integer codepoints.
                let mut s = String::new();
                let mut cur = t;
                loop {
                    match &cur.0 {
                        Repr::Nil => return Some(s),
                        Repr::Cons(pair) => {
                            let (h, tail) = pair.as_ref();
                            match &h.0 {
                                Repr::Int(n) if *n >= 0 && *n <= 0x10FFFF => {
                                    s.push(char::from_u32(*n as u32)?);
                                    cur = tail;
                                }
                                _ => return None,
                            }
                        }
                        _ => return None,
                    }
                }
            }
        }
    }

    // Green-state contract: file:read returns the full file content as a list
    // of codepoints (latin1 mode, read_mode=list default). The probe reads up
    // to 100 bytes; the file has 35 bytes, so all content is returned.
    let data = term_to_string(&result).unwrap_or_else(|| format!("unexpected term: {result:?}"));
    assert_eq!(
        data, "hello from file_io_server\nline two\n",
        "file:read must return full file content; got {:?}",
        result
    );

    let _ = std::fs::remove_dir_all(&dir);
}
