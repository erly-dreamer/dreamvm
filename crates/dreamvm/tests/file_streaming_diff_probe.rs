//! Differential probe: the `file:*` streaming surface through the
//! `file_io_server` Pid-based IoDevice, pinned to OTP 29.0.1.
//!
//! The `prim_file:*` NIF surface is swept clean elsewhere; this probe targets
//! the higher-level `file:*` module API as it actually runs in a booted node:
//! `file:open/2` (binary mode) routes through `file_server_2` ->
//! `file_io_server:start_link`, returning a Pid, and every positioned /
//! streaming op (`position/2`, `read/2`, `read_line/1`, `pread/2,3`,
//! `pwrite/2,3`, `truncate/1`, `sync/1`, `datasync/1`) dispatches as an
//! `io_request` to that Pid. This is the path Phoenix / inets static-file
//! serving exercises, so the whence semantics and the `{ok, _}` / `eof` reply
//! shapes must match C BEAM byte-for-byte.
//!
//! The expected values are pinned from a direct OTP 29.0.1 escript probe over
//! the same byte sequence (see the comment block above the assertions). The
//! probe returns one big proplist so a divergence names the exact operation.
//!
//! OTP source: `lib/kernel/src/file.erl` (`position/2`, `read_line/1`,
//! `pread/3`, `pwrite/3`, `truncate/1`), `file_io_server.erl` (the io_request
//! dispatch), `prim_file.erl` (the NIF wrappers the io-server calls).
//!
//! Like `file_io_server_probe.rs`, this needs OTP 29.0.1 (provisioned by
//! `mise install`); without it the test prints a skip line and exits clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ExitReason, ProcessStatus};
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Harness (mirrors file_io_server_probe.rs)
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
        name: "file_streaming_diff_probe_kernel_boot".into(),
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

/// Wall-clock budget for parking on an in-flight async-I/O trap before
/// declaring a genuine deadlock. The `file:*` ops route through
/// `file_io_server`, which calls `prim_file:*` BIFs that return
/// `NativeOutcome::Trap(future)` backed by `tokio::spawn_blocking` (sync,
/// datasync, pread, pwrite, ...). On a local SSD those complete in
/// microseconds, but under heavy CPU contention the blocking thread can
/// take many milliseconds to be scheduled, so the budget is generous.
const TRAP_PARK_BUDGET_MS: u64 = 30_000;

fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    // A `Drained` slot means no process is currently runnable. That is a
    // deadlock ONLY when nothing is pending. A process parked in
    // `TrapWaiting` on a `NativeOutcome::Trap` file-I/O future drains too: its
    // trap runs on a tokio blocking thread and `resume_completed_traps`
    // (fired at the top of the next `run_one`) wakes it once the result
    // lands. Under CPU saturation that blocking thread may not be scheduled
    // for several consecutive slots, so a naive consecutive-drain counter
    // false-positives as a deadlock. Mirror the `BootExecutor` drive loop:
    // on a drain, if anything is `TrapWaiting`, sleep briefly and retry
    // under a bounded wall-clock budget; only flag a real deadlock when the
    // run queue is empty AND no trap is in flight.
    let mut consecutive_idle_drains = 0;
    let mut trap_park_ms_total: u64 = 0;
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
                let has_trap_waiting = sched.process_table().iter_pids().any(|pid| {
                    sched
                        .process_table()
                        .get(&pid)
                        .map(|p| p.status == ProcessStatus::TrapWaiting)
                        .unwrap_or(false)
                });
                if has_trap_waiting {
                    // In-flight async file I/O: a park, not a deadlock. Yield
                    // the thread so the tokio blocking pool can make progress,
                    // then retry. The idle counter stays reset.
                    if trap_park_ms_total >= TRAP_PARK_BUDGET_MS {
                        return Err(format!(
                            "process parked in TrapWaiting for >{TRAP_PARK_BUDGET_MS}ms: \
                             a file-I/O trap never completed (genuine missing wakeup)"
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    trap_park_ms_total += 1;
                    consecutive_idle_drains = 0;
                } else {
                    // Nothing pending: a real round-trip deadlocked.
                    consecutive_idle_drains += 1;
                    if consecutive_idle_drains > 10 {
                        return Err("scheduler drained 10+ times consecutively with no \
                                    pending trap: deadlock, entry not done"
                            .into());
                    }
                }
            }
            _ => consecutive_idle_drains = 0,
        }
    }
    Err("entry did not complete within 500_000 slots".into())
}

// ---------------------------------------------------------------------------
// Term decoding helpers
// ---------------------------------------------------------------------------

/// Walk a proper list, calling `f` on each element. Returns Err on improper.
fn for_each_list_elem<F: FnMut(&Term)>(list: &Term, mut f: F) -> Result<(), String> {
    let mut cur = list.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(()),
            ReprView::Cons(h, t) => {
                f(h);
                cur = t.clone();
            }
            other => return Err(format!("improper list element: {other:?}")),
        }
    }
}

/// Render a Term as a compact, comparable string for OTP-shape assertions.
/// Covers exactly the shapes the probe returns: `ok`, `eof`, `{ok, Bin}`,
/// `{ok, Int}`, `{ok, [Bin, ...]}`, and bare binaries / integers.
fn render(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Binary(b) => format!("<<{:?}>>", String::from_utf8_lossy(b)),
        ReprView::Nil => "[]".to_string(),
        ReprView::Tuple(elems) => {
            let parts: Vec<String> = elems.iter().map(render).collect();
            format!("{{{}}}", parts.join(", "))
        }
        ReprView::Cons(_, _) => {
            let mut parts = Vec::new();
            let _ = for_each_list_elem(t, |e| parts.push(render(e)));
            format!("[{}]", parts.join(", "))
        }
        other => format!("{other:?}"),
    }
}

/// Decode the probe's `[{Key, Value}]` proplist into `(key, rendered_value)`
/// pairs in list order.
fn decode_proplist(result: &Term) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for_each_list_elem(result, |pair| {
        if let ReprView::Tuple(elems) = pair.view()
            && elems.len() == 2
        {
            let key = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                other => format!("{other:?}"),
            };
            out.push((key, render(&elems[1])));
            return;
        }
        out.push(("<malformed>".to_string(), render(pair)));
    })?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// Drive the full `file:*` positioned/streaming surface through a
/// `file_io_server` Pid and assert OTP-pinned reply shapes.
#[test]
fn file_streaming_surface_matches_otp() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio multi-thread runtime");
    rt.block_on(async { file_streaming_surface_matches_otp_inner() });
}

fn file_streaming_surface_matches_otp_inner() {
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

    let dir = unique_tmpdir("file-streaming-diff-probe");
    let probe_file = dir.join("probe.bin");
    let probe_path = probe_file.to_string_lossy().into_owned();
    let path_escaped = probe_path.replace('\\', "\\\\").replace('"', "\\\"");

    // The probe opens the file fresh (writing the seed bytes itself so the run
    // is hermetic), exercises every positioned op, then re-opens for read_line.
    // It returns a single `[{Key, Value}]` proplist. Each value is asserted
    // against the OTP 29.0.1 escript oracle below.
    let probe_src = format!(
        "-module(file_streaming_diff_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             F = \"{path}\",\n\
             ok = file:write_file(F, <<\"0123456789ABCDEF\">>),\n\
             {{ok, Fd}} = file:open(F, [read, write, binary]),\n\
             P = [\n\
               {{pos_bof,      file:position(Fd, bof)}},\n\
               {{pos_bof3,     file:position(Fd, {{bof,3}})}},\n\
               {{read3_at3,    file:read(Fd, 3)}},\n\
               {{pos_cur,      file:position(Fd, cur)}},\n\
               {{pos_cur_neg2, file:position(Fd, {{cur,-2}})}},\n\
               {{pos_eof,      file:position(Fd, eof)}},\n\
               {{pos_eof_neg4, file:position(Fd, {{eof,-4}})}},\n\
               {{read_rest,    file:read(Fd, 100)}},\n\
               {{read_at_eof,  file:read(Fd, 1)}},\n\
               {{pos_int5,     file:position(Fd, 5)}},\n\
               {{read1,        file:read(Fd, 1)}},\n\
               {{pwrite_at0,   file:pwrite(Fd, 0, <<\"XY\">>)}},\n\
               {{pread_0_2,    file:pread(Fd, 0, 2)}},\n\
               {{pread_list,   file:pread(Fd, [{{0,2}},{{4,2}}])}},\n\
               {{pos_trunc,    file:position(Fd, 8)}},\n\
               {{truncate,     file:truncate(Fd)}},\n\
               {{sync,         file:sync(Fd)}},\n\
               {{datasync,     file:datasync(Fd)}},\n\
               {{close,        file:close(Fd)}}\n\
             ],\n\
             {{ok, Final}} = file:read_file(F),\n\
             ok = file:write_file(F, <<\"line1\\nline2\\nnoeol\">>),\n\
             {{ok, Fd2}} = file:open(F, [read, binary]),\n\
             L = [\n\
               {{read_line1,   file:read_line(Fd2)}},\n\
               {{read_line2,   file:read_line(Fd2)}},\n\
               {{read_line3,   file:read_line(Fd2)}},\n\
               {{read_line_eof, file:read_line(Fd2)}}\n\
             ],\n\
             ok = file:close(Fd2),\n\
             P ++ [{{final_bytes, Final}}] ++ L.\n",
        path = path_escaped
    );
    compile(&erlc, &dir, "file_streaming_diff_probe", &probe_src);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);

    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed");

    use dreamvm_process::RegName;
    let fs2_name = sched.atom_table().intern("file_server_2").expect("atom");
    assert!(
        matches!(
            sched.process_table().whereis_name(&fs2_name),
            Some(RegName::Pid(_))
        ),
        "file_server_2 must be registered after kernel boot"
    );

    let beam_bytes =
        std::fs::read(dir.join("file_streaming_diff_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower probe module");
    sched.register_module(Arc::new(module.clone()));

    let run_atom = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_atom,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry).expect("probe must complete");
    let pairs = decode_proplist(&result).expect("probe result must be a proplist");

    // OTP 29.0.1 oracle (escript over the same byte sequence). Each entry is
    // `(key, expected_rendered_value)`. A mismatch names the exact operation.
    let expected: &[(&str, &str)] = &[
        ("pos_bof", "{ok, 0}"),
        ("pos_bof3", "{ok, 3}"),
        ("read3_at3", "{ok, <<\"345\">>}"),
        ("pos_cur", "{ok, 6}"),
        ("pos_cur_neg2", "{ok, 4}"),
        ("pos_eof", "{ok, 16}"),
        ("pos_eof_neg4", "{ok, 12}"),
        ("read_rest", "{ok, <<\"CDEF\">>}"),
        ("read_at_eof", "eof"),
        ("pos_int5", "{ok, 5}"),
        ("read1", "{ok, <<\"5\">>}"),
        ("pwrite_at0", "ok"),
        ("pread_0_2", "{ok, <<\"XY\">>}"),
        ("pread_list", "{ok, [<<\"XY\">>, <<\"45\">>]}"),
        ("pos_trunc", "{ok, 8}"),
        ("truncate", "ok"),
        ("sync", "ok"),
        ("datasync", "ok"),
        ("close", "ok"),
        ("final_bytes", "<<\"XY234567\">>"),
        ("read_line1", "{ok, <<\"line1\\n\">>}"),
        ("read_line2", "{ok, <<\"line2\\n\">>}"),
        ("read_line3", "{ok, <<\"noeol\">>}"),
        ("read_line_eof", "eof"),
    ];

    // Match by key (list order is the probe's order, which equals `expected`
    // order, but assert by key so a reorder still reports the right op).
    for (key, want) in expected {
        let got = pairs
            .iter()
            .find(|(k, _)| k == key)
            .unwrap_or_else(|| panic!("probe result missing key {key:?}; got {pairs:?}"));
        assert_eq!(
            &got.1, want,
            "file:* op {key:?} diverges from OTP 29.0.1: got {}, want {want}",
            got.1
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
