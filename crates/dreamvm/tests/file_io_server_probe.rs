//! Probe: `file:open/2` -> `file_io_server` Pid-based IoDevice -> io_request round-trip.
//!
//! ## What this proves (B3 + residue-2 green-state contract)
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
//! The returned Pid is the file_io_server process. Both io_request dispatch paths
//! are exercised on a real temp file:
//!
//! - `file:read(Pid, N)` -> `{get_chars, latin1, '', N}` path (B3 gate).
//! - `io:get_line(Pid, "")` -> `{get_line, unicode, ""}` path (residue 2).
//!
//! ## Residue 2 root cause (byte_size on MatchContext)
//!
//! `io:get_line/2` previously deadlocked because `file_io_server:io_request/2`
//! raised `error:badarg` before sending the `{io_reply, ...}`, leaving the
//! caller's `IoReplyPassthrough` slot unfilled forever.
//!
//! The badarg came from `erlang:byte_size/1` being called on a `MatchContext`
//! rather than a plain `Binary`. OTP 29 compiles `io_lib:collect_line_bin/4`
//! to invoke `byte_size` on the match context directly (type-annotated
//! `{t_bs_matchable,1}`), which OTP's C BIF handles uniformly. DREAM's
//! `bif_byte_size` previously only handled `Repr::Binary`, not
//! `Repr::MatchContext`. The fix adds the `MatchContext` arm: remaining bits / 8.
//!
//! With the fix, `file_io_server` completes the get_line request and replies
//! `{io_reply, ReplyAs, Line}`. `send_with_token` intercepts the message and
//! fills the `IoReplyPassthrough` slot, which `resume_completed_traps` polls
//! on the next scheduler slot to unpark the caller.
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
use dreamvm_term::{ReprView, Term};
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

/// `file:open/2` -> `file_io_server` Pid IoDevice -> both io_request dispatch paths.
///
/// Depends on `file_server_2` being registered (B2 green). Exercises the real
/// OTP path end-to-end: file:open routes through file_server_2 ->
/// file_io_server:start_link, returning a Pid.
///
/// Two io_request dispatch paths are exercised:
///
/// 1. `file:read(Pid, 26)` -> `{get_chars, latin1, '', 26}` path (B3 gate).
///    Sends via io:request -> bc_req -> net_kernel:dflag_unicode_io=true ->
///    arity-4 handler -> get_chars/3 -> prim_file:read -> reply.
///
/// 2. `io:get_line(Pid, "")` -> `{get_line, unicode, ""}` path (residue 2 fix).
///    DREAM's bif_io_get_line_2 sends the io_request directly to the Pid and
///    traps via IoReplyPassthrough. file_io_server calls io_lib:collect_line_bin
///    which calls `byte_size` on a MatchContext (OTP 29 leaves the binary tail
///    `T` in `<<$\n, T/binary>>` as a match context rather than a sub-binary).
///    Fixed by adding MatchContext support to bif_byte_size: for a byte-aligned
///    context, returns `bits_remaining() / 8`.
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
    //
    // The content is laid out so three reads have deterministic boundaries:
    //   bytes  0..26  -- "hello from file_io_server\n"  (file:read(Fd, 26))
    //   bytes 26..31  -- "ABCDE"                         (io:get_chars(Fd, '', 5))
    //   bytes 31..40  -- "line two\n"                    (io:get_line(Fd, ""))
    let dir = unique_tmpdir("file-io-server-probe");
    let probe_file = dir.join("probe.txt");
    std::fs::write(&probe_file, "hello from file_io_server\nABCDEline two\n")
        .expect("write probe.txt");

    // Compile the Erlang probe:
    //   1. Opens via file:open/2 (non-raw -> file_server_2 -> file_io_server Pid).
    //   2. file:read(Fd, 26) exercises the {get_chars, latin1, '', 26} path.
    //   3. io:get_line(Fd, "") exercises the {get_line, unicode, ""} path.
    //   4. Closes the file and returns {ReadData, LineData}.
    let probe_path_erlang = probe_file.to_string_lossy().into_owned();
    // Gate probe: exercises both io_request dispatch paths through file_io_server.
    //
    // 1. file:read(Fd, N) -> {get_chars, latin1, '', N} path (B3 gate).
    // 2. io:get_line(Fd, "") -> {get_line, unicode, ""} path (residue 2 fix).
    //
    // Both paths end with DREAM's IoReplyPassthrough slot being filled by
    // send_with_token when file_io_server replies {io_reply, ReplyAs, Data}.
    // The BIF trap future resolves and the caller process resumes.
    //
    // Returns {ReadData, GetLineData} so the assertion can check both.
    let probe_src = format!(
        "-module(file_io_server_probe).\n\
         -export([run/0]).\n\
         %% Exercises the get_chars (file:read AND io:get_chars) and get_line\n\
         %% io_request paths through file_io_server. Returns\n\
         %% {{ReadData, CharsData, GetLineData}}.\n\
         run() ->\n\
             {{ok, Fd}} = file:open(\"{path}\", [read]),\n\
             true = is_pid(Fd),\n\
             %% file:read exercises the {{get_chars, latin1, '', N}} io_request path.\n\
             {{ok, ReadData}} = file:read(Fd, 26),\n\
             %% io:get_chars(Fd, '', N) exercises the io:get_chars/3 BIF's\n\
             %% device-Pid routing -- the BIF must send the io_request to the\n\
             %% file_io_server Pid, not the caller's group leader.\n\
             CharsData = io:get_chars(Fd, '', 5),\n\
             %% io:get_line exercises the {{get_line, unicode, \"\"}} path.\n\
             %% file_io_server:io_request calls byte_size on a match context\n\
             %% (OTP 29 compiles collect_line_bin to use match contexts directly).\n\
             Line = io:get_line(Fd, \"\"),\n\
             ok = file:close(Fd),\n\
             {{ReadData, CharsData, Line}}.\n",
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
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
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
        match t.view() {
            ReprView::Binary(b) => std::str::from_utf8(b).ok().map(str::to_owned),
            _ => {
                // List of integer codepoints.
                let mut s = String::new();
                let mut cur = t;
                loop {
                    match cur.view() {
                        ReprView::Nil => return Some(s),
                        ReprView::Cons(pair_h, pair_t) => {
                            let (h, tail) = (pair_h, pair_t);
                            match h.view() {
                                ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                                    s.push(char::from_u32(n as u32)?);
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

    // Green-state contract: the probe returns {ReadData, CharsData, GetLineData}.
    //
    // ReadData:    file:read(Fd, 26)      via get_chars -- first line incl \n (26 bytes).
    // CharsData:   io:get_chars(Fd, '', 5) via get_chars -- "ABCDE" (the 5 chars after).
    // GetLineData: io:get_line(Fd, "")    via get_line -- "line two\n".
    //
    // file_io_server returns data in list mode (read_mode=list) for [read] opens.
    // io:get_chars / io:get_line in OTP's file_io_server return charlists.
    let (read_data, chars_data, get_line_data) = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => (&elems[0], &elems[1], &elems[2]),
        _ => panic!("expected {{ReadData, CharsData, GetLineData}} tuple, got: {result:?}"),
    };
    let read_str =
        term_to_string(read_data).unwrap_or_else(|| format!("unexpected read term: {read_data:?}"));
    assert_eq!(
        read_str, "hello from file_io_server\n",
        "file:read must return first line; got {:?}",
        read_data
    );
    // io:get_chars/3 must route the io_request to the file_io_server Pid (NOT the
    // caller's group leader). Pre-fix, the BIF ignored the device argument and
    // sent the request to the GL, so a file device returned the atom `eof`.
    let chars_str = term_to_string(chars_data)
        .unwrap_or_else(|| format!("unexpected get_chars term: {chars_data:?}"));
    assert_eq!(
        chars_str, "ABCDE",
        "io:get_chars(Fd, '', 5) must read 5 chars from the file device; got {:?} \
         (the atom `eof` here means the BIF mis-routed the request to the group leader)",
        chars_data
    );
    let line_str = term_to_string(get_line_data)
        .unwrap_or_else(|| format!("unexpected get_line term: {get_line_data:?}"));
    assert_eq!(
        line_str, "line two\n",
        "io:get_line must return third segment; got {:?}",
        get_line_data
    );

    let _ = std::fs::remove_dir_all(&dir);
}
