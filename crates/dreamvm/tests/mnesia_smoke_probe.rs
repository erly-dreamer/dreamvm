//! mnesia empirical smoke probe.
//!
//! Drives `mnesia:start()` + `mnesia:create_table/2` + write + read transactions
//! through DREAM to capture the first failure mode and document blockers.
//!
//! The probe uses `schema_location = ram` to avoid disk_log/dets/file_server_2.
//! mnesia depends on `[kernel, stdlib]`; the probe boots kernel via
//! `BootExecutor` and starts stdlib inside the Erlang probe function.
//!
//! This test is `#[ignore]`d permanently -- it is a diagnostic instrument,
//! not a gate. Run it manually:
//!
//! ```sh
//! RUST_MIN_STACK=67108864 cargo test -p dreamvm --test mnesia_smoke_probe \
//!   -- --nocapture --ignored
//! ```
//!
//! ## Observed failure (B1) -- root cause: missing `erlang:setelement/3`
//!
//! Root cause: `erlang:setelement/3` was absent from DREAM's BIF table.
//! `mnesia_schema:do_set_schema/2` calls `wild/2` (line 279 of mnesia_schema.erl)
//! which calls `setelement(1, Wp0, RecName)`. The missing BIF raised
//! `error:undefined`, which propagated via `mnesia_sp:init_proc`'s catch ->
//! `mnesia_monitor:terminate_proc` -> `mnesia_lib:fatal`. `fatal` called
//! `mnesia_tm:get_info(2000)` (self-send + `receive after 2000`), parking
//! the scheduler for 2 seconds. Observers saw a "true deadlock" at ~120 slots
//! because the single-step `run_one` probe loop returned `Drained` before the
//! 2-second timer fired.
//!
//! **Fix**: added `erlang:setelement/3` to `dreamvm-bif-erlang/src/stdlib.rs`.
//!
//! ## Observed failure (B1r) -- wrong Tab name in `already_exists`
//!
//! After the setelement fix, `create_table` returned
//! `{aborted, {already_exists, {tidstore, 32, [], 1}}}` -- the `#tidstore`
//! record was appearing as the table name due to a Y-register bug where
//! the `caller_y_top` was not being saved/restored at `call_last` sites.
//! Fixed by the `caller_y_top` interp fix (closed before this session).
//!
//! ## Observed failure (B1r2) -- `{already_exists, my_tab}` (FIXED)
//!
//! After the caller_y_top fix, `create_table` returned
//! `{aborted, {already_exists, my_tab}}`. Root cause: the HO BIF tail-call
//! path (`call_ext_last ets:foldl/3` in `check_if_exists/1`) did not pop the
//! caller's call frame before raising `ApplyFunRequested`. The leftover frame
//! caused `make_create_table` to execute twice: the second execution saw the
//! `{op, create_table, ...}` entry in the Store that the first execution had
//! generated, making `check_if_exists` return `true` and triggering the abort.
//!
//! **Fix**: in `op_call_ext_only` for the ETS HO BIF `ApplyFunCall` arm,
//! pop the caller frame and use its `return_ip` as `resume_ip`. Same fix
//! applied to the maps HO BIF arm.
//!
//! **Status**: ALL STEPS PASS -- full green smoke (start + create_table +
//! write transaction + read transaction).
//!
//! See `docs/process/mnesia-smoke-investigation.md` for the full analysis.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::RegName;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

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

fn compile_erl(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation failed for {name}");
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Drive the scheduler until the entry process exits, raises, or the
/// scheduler drains. On drain, prints registered process names and the
/// last 60 run_one() results to aid investigation.
fn drive_entry(
    sched: &mut Scheduler,
    entry: &erly_symbols::Pid,
    max_slots: usize,
) -> dreamvm_term::Term {
    let mut last_results: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    for slot in 0..max_slots {
        let r = sched.run_one();
        let summary = match &r {
            RunResult::Yielded(pid) => format!("Yielded({pid:?})"),
            RunResult::Waiting(pid) => format!("Waiting({pid:?})"),
            RunResult::Exited(pid, reason, _) => format!("Exited({pid:?},{reason:?})"),
            RunResult::Exception(pid, exc) => format!("Exception({pid:?},{exc:?})"),
            RunResult::Drained => "Drained".to_string(),
            _ => "Other".to_string(),
        };
        if last_results.len() > 60 {
            last_results.pop_front();
        }
        last_results.push_back(summary);

        match r {
            RunResult::Exited(pid, _, value) if &pid == entry => {
                eprintln!("[mnesia_smoke_probe] entry exited normally after ~{slot} slots");
                return value;
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!(
                    "[mnesia_smoke_probe] probe raised exception after ~{slot} slots:\n  {exc:?}"
                )
            }
            RunResult::Drained => {
                eprintln!("[mnesia_smoke_probe] last 60 run_one results before drain:");
                for r in &last_results {
                    eprintln!("  {r}");
                }
                // Print registered process names and their pids.
                let reg = sched.process_table().registered_names();
                eprintln!(
                    "[mnesia_smoke_probe] registered names at drain ({} total):",
                    reg.len()
                );
                for name_idx in &reg {
                    let name_str = name_idx.atom().as_str();
                    if let Some(RegName::Pid(pid)) = sched.process_table().whereis_name(name_idx) {
                        eprintln!("  {} = <{}.{}>", name_str, pid.id(), pid.serial());
                    }
                }
                eprintln!(
                    "[mnesia_smoke_probe] process count: {}",
                    sched.process_count()
                );
                panic!(
                    "[mnesia_smoke_probe] scheduler drained without probe process exiting \
                     (after ~{slot} slots)"
                )
            }
            _ => {}
        }
    }
    panic!("[mnesia_smoke_probe] probe did not reach terminal state in {max_slots} slots")
}

/// mnesia smoke probe: start -> create_table -> write txn -> read txn.
///
/// Uses `schema_location = ram` to avoid disk_log/dets/file_server_2.
/// Run with `RUST_MIN_STACK=67108864 ... --nocapture --ignored` to observe
/// the failure.
#[test]
#[ignore = "diagnostic instrument; run manually with --nocapture --ignored"]
fn mnesia_smoke_start_create_write_read() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP mnesia_smoke_probe: mise OTP 29.0.1 not installed");
        return;
    };

    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!(
            "SKIP mnesia_smoke_probe: erlc not found at {}",
            erlc.display()
        );
        return;
    }

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    // Boot a scheduler with the full OTP code path (kernel + stdlib + mnesia).
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Boot OTP kernel AC + logger, same as the phase3 probe.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let boot_script = BootScript {
        name: "mnesia_smoke_boot".into(),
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
    };

    let boot_result = BootExecutor::new(&mut sched).run(&boot_script);
    if let Err(e) = boot_result {
        panic!("[mnesia_smoke_probe] kernel boot failed (pre-condition):\n  {e}");
    }
    eprintln!("[mnesia_smoke_probe] kernel boot OK; proceeding to mnesia:start()");

    // Compile and run the probe.
    // The probe starts stdlib (mnesia dep) then mnesia with schema_location=ram
    // (avoids disk_log/dets/file_server_2 for the in-memory smoke case).
    let probe_src = r#"-module(mnesia_smoke_probe).
-export([run/0]).
run() ->
    %% mnesia depends on [kernel, stdlib]. Start stdlib before mnesia:start().
    case application:ensure_all_started(stdlib) of
        {ok, _} -> ok;
        {error, StdlibErr} -> erlang:error({stdlib_start_failed, StdlibErr})
    end,
    %% Use ram schema to avoid disk_log / dets / file_server_2.
    application:set_env(mnesia, schema_location, ram),
    case mnesia:start() of
        ok -> ok;
        {error, {already_started, mnesia}} -> ok;
        {error, StartErr} -> erlang:error({mnesia_start_failed, StartErr})
    end,
    case mnesia:create_table(my_tab, [{attributes, [k, v]}]) of
        {atomic, ok} -> ok;
        {aborted, CreateErr} -> erlang:error({create_table_failed, CreateErr})
    end,
    case mnesia:transaction(fun() -> mnesia:write({my_tab, k1, v1}) end) of
        {atomic, ok} -> ok;
        {aborted, WriteErr} -> erlang:error({write_failed, WriteErr})
    end,
    case mnesia:transaction(fun() -> mnesia:read({my_tab, k1}) end) of
        {atomic, [{my_tab, k1, v1}]} -> pass;
        {atomic, Other} -> erlang:error({unexpected_read, Other});
        {aborted, ReadErr} -> erlang:error({read_failed, ReadErr})
    end.
"#;

    let dir = unique_tmpdir("mnesia-smoke");
    compile_erl(&erlc, &dir, "mnesia_smoke_probe", probe_src);

    sched.code_path_mut().add_pathz(dir.clone());

    let beam_bytes = std::fs::read(dir.join("mnesia_smoke_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse probe .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower probe .beam");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern `run`");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Drive with a generous slot budget: mnesia supervisor tree is ~10 processes.
    // All four steps (start, create_table, write txn, read txn) now pass.
    // 2M confirms any future drain would be starvation, not a scheduler bug.
    let result = drive_entry(&mut sched, &entry, 2_000_000);

    use dreamvm_term::ReprView;
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {
            eprintln!("[mnesia_smoke_probe] ALL STEPS PASSED -- full green smoke");
        }
        other => panic!(
            "[mnesia_smoke_probe] probe returned unexpected value: {other:?}\n\
             Expected atom `pass` from run/0 after all four steps."
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
