//! `:dbg` standard tracer end-to-end verification probe.
//!
//! `:dbg` is OTP's text-based trace facility (lib/runtime_tools/src/dbg.erl).
//! It is used by the OTP debugger and Observer. The implementation is pure
//! Erlang built on top of `erlang:trace/3` and the OTP 27 session-scoped
//! `trace:*` BIFs (which DREAM implements in `dreamvm-bif-erlang::trace`).
//!
//! ## What the probe asserts (the green-state contract)
//!
//! 1. `dbg:tracer/0` can be called without crashing: the `dbg` gen-server
//!    process starts, registers under the name `dbg`, and calls
//!    `trace:session_create(dbg, TracerPid, [])` ->
//!    `erts_internal:trace_session_create/3` to allocate a trace session.
//! 2. After `dbg:tracer/0` returns `{ok, DbgPid}`, the `dbg` atom is
//!    registered in the process table.
//! 3. `dbg:p(all, [call])` routes through
//!    `trace:process(Session, all, true, [call])` ->
//!    `erts_internal:trace/4`, setting `TRACE_CALLS` on all existing processes.
//! 4. `dbg:tpl(lists, sort, 1, [])` routes through
//!    `dbg:get_trace_session(node())` ->
//!    `erlang:process_info(DbgPid, [{dictionary, node()}])` ->
//!    `rpc:call(node(), trace, function, [Session, {lists,sort,1}, [], [local]])` ->
//!    `erts_internal:trace_pattern/4`.
//!
//! ## Known gap blocking step 4 (why the full test is #[ignore])
//!
//! `dbg:tpl/4` calls `dbg:get_trace_session(Node)`, which calls:
//!   ```erlang
//!   erlang:process_info(ensure(), [{dictionary, Node}])
//!   ```
//! This uses the 2-tuple item form `{dictionary, Key}` in `process_info/2`'s
//! list-of-items argument.  OTP documents this as ERTS_PI_FLAG_KEY_TUPLE2
//! in `erts/emulator/beam/erl_bif_info.c:852`:
//!   ```c
//!   {am_dictionary, 3, ERTS_PI_FLAG_FORCE_SIG_SEND|ERTS_PI_FLAG_KEY_TUPLE2, ...}
//!   ```
//! which allows `{dictionary, Key}` to look up a specific entry from the
//! process dictionary rather than returning the whole dict.
//!
//! DREAM's `process_info/2` list form only accepts atom keys (line 3736 in
//! `dreamvm-bif-erlang::process::bif_process_info`):
//!   ```rust
//!   if !matches!(inner_key.0, Repr::Atom(_)) {
//!       return Err(Exception::badarg_no_interner());
//!   }
//!   ```
//! The 2-tuple `{dictionary, Node}` is not an atom, so DREAM raises `badarg`.
//!
//! ## Fix required to green the full probe
//!
//! In `dreamvm-bif-erlang::process::bif_process_info`, extend the list-form
//! dispatch to handle `{dictionary, Key}` tuple items by looking up `Key` in
//! the target process's process dictionary. The return shape must be:
//!   `[{{dictionary, Key}, Value}]`
//! (i.e. the key is the 2-tuple `{dictionary, Key}`, not the atom `dictionary`,
//! and the value is the associated dictionary value or `undefined`).
//!
//! OTP source for the return shape:
//!   `erts/emulator/beam/erl_bif_info.c` `process_info_2` + `process_info_aux`
//!   ERTS_PI_IX_DICTIONARY case with ERTS_PI_FLAG_KEY_TUPLE2.
//!
//! Note: implementing this also requires cross-process pdict access from the
//! BIF layer. The pdict currently lives in the interpreter's `ProcessImpl`
//! (layer 7), not in the `Process` struct accessible from layer 6 BIFs.
//! The fix must either:
//!   (a) expose the pdict snapshot via a scheduler-level API, or
//!   (b) intercept `{dictionary, Key}` process_info lookups in the interp
//!       dispatch path (similar to how `current_function` and `current_location`
//!       are intercepted via `process_info_self_exec_state`).
//!
//! ## OTP citation
//!
//! OTP source: `lib/runtime_tools/src/dbg.erl` (Ericsson AB 1996-2026,
//! Apache 2.0).  Key entry points:
//!   - `tracer/0`         -- spawns dbg server + tracer process + session_create
//!   - `p/2`              -- routes to `trace:process/4`
//!   - `tpl/4`            -- routes to `trace:function/4` via rpc on local node
//!   - `get_trace_session/1` -- reads session from dbg server's pdict via
//!                           `process_info(ensure(), [{dictionary, Node}])`
//!
//! ## Skipped (not failed) when `mise` OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP. CI provisions mise (per
//! `docs/process/bootstrap.md`); locally a developer without `mise` sees a
//! "skip notice" line and the test exits clean.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_process::RegName;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared pattern with phase3 probes)
// ---------------------------------------------------------------------------

/// The `mise`-pinned OTP install root. Returns `None` when not installed --
/// the calling test prints a skip notice and returns cleanly.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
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

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "dbg_tracer_probe".into(),
        version: "1.0".into(),
        instructions,
    }
}

// ---------------------------------------------------------------------------
// Probe: partial path (steps 1-3 green; step 4 blocked)
// ---------------------------------------------------------------------------

/// `:dbg` tracer partial probe -- steps 1+2+3 only.
///
/// Verifies that `dbg:tracer/0` and `dbg:p(all, [call])` execute without
/// crashing, and that the `dbg` server is registered after `dbg:tracer/0`.
/// Step 4 (`dbg:tpl/4`) is blocked by the `{dictionary, Key}` process_info
/// gap documented in the module-level comment; see `dbg_tracer_tpl_blocked`
/// for the ignored companion test.
///
/// ## Call chain exercised
///
/// `dbg:tracer/0`
///   -> `dbg:start(TracerFun)` -> `spawn + register(dbg, self())`
///   -> `req({tracer, TracerFun})` -> `trace:session_create(dbg, TracerPid, [])`
///   -> `erts_internal:trace_session_create/3` [DREAM BIF]
///
/// `dbg:p(all, [call])`
///   -> `req({p, all, [call]})` -> `trace_process(all, [call])`
///   -> `trac(all, true, [call])` -> `trac(Node, NodeInfo, all, true, [call])`
///   -> `rpc:call(node(), dbg, erlang_trace, [Session, all, true, [call]])`
///   -> `erpc:call` local path -> `dbg:erlang_trace(Session, all, true, [call])`
///   -> `trace:process(Session, all, true, [call])`
///   -> `erts_internal:trace/4` [DREAM BIF]
///
/// OTP source: `lib/runtime_tools/src/dbg.erl` (Ericsson AB 1996-2026).
#[test]
fn dbg_tracer_and_p_work() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping dbg_tracer_and_p_work: mise OTP 29.0.1 not installed");
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Boot kernel AC + logger.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the dbg probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let script = make_script(vec![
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
        // Step 1+2: dbg:tracer/0
        // Spawns the dbg gen-server process, registers it under `dbg`, spawns
        // a separate tracer process, and calls trace:session_create/3 ->
        // erts_internal:trace_session_create/3 [DREAM BIF].
        // OTP: lib/runtime_tools/src/dbg.erl:tracer/0 -> start/1 -> loop/4
        BootInstruction::Apply(ApplyEntry {
            module: atom("dbg"),
            function: atom("tracer"),
            args: vec![],
        }),
        // Step 3: dbg:p(all, [call])
        // Routes to erts_internal:trace/4 for all existing processes.
        // OTP: lib/runtime_tools/src/dbg.erl:p/2 -> trac/3 -> erlang_trace/4
        //   -> trace:process/4 -> erts_internal:trace/4 [DREAM BIF]
        BootInstruction::Apply(ApplyEntry {
            module: atom("dbg"),
            function: atom("p"),
            args: vec![
                EtfTerm::Atom(atom("all")),
                EtfTerm::List {
                    elements: vec![EtfTerm::Atom(atom("call"))],
                    tail: Box::new(EtfTerm::Nil),
                },
            ],
        }),
    ]);

    let outcome = BootExecutor::new(&mut sched).run(&script);
    if let Err(e) = outcome {
        panic!(
            "dbg_tracer_and_p_work: BootExecutor failed -- unexpected gap.\n\
             Steps 1-3 (dbg:tracer/0 + dbg:p(all, [call])) should complete\n\
             without error. Error: {e}"
        );
    }

    // Assertion: `dbg` is registered after dbg:tracer/0.
    // OTP: dbg:start/1 -> spawn + register(dbg, self()).
    let dbg_atom = atoms.intern("dbg").expect("atom");
    match sched.process_table().whereis_name(&dbg_atom) {
        Some(RegName::Pid(pid)) => {
            assert!(
                sched.process_table().get(&pid).is_some(),
                "dbg server must remain alive after dbg:tracer/0 completes"
            );
        }
        Some(other) => panic!("dbg must be registered as a Pid; got {other:?}"),
        None => panic!(
            "dbg:tracer/0 must register the dbg server under the atom 'dbg';\n\
             process table does not contain 'dbg' after boot. This indicates\n\
             dbg:start/1 -> register(dbg, self()) did not execute."
        ),
    }
}

// ---------------------------------------------------------------------------
// Probe: full path (blocked by process_info {dictionary, Key} gap)
// ---------------------------------------------------------------------------

/// `:dbg` standard tracer full end-to-end probe.
///
/// ## BLOCKED -- `process_info(Pid, [{dictionary, Key}])` not yet implemented
///
/// `dbg:tpl/4` calls `dbg:get_trace_session(Node)`, which calls:
///   ```erlang
///   erlang:process_info(ensure(), [{dictionary, Node}])
///   ```
/// This uses the 2-tuple item form `{dictionary, Key}` in the list-of-items
/// argument of `process_info/2`. OTP supports this via `ERTS_PI_FLAG_KEY_TUPLE2`
/// (`erts/emulator/beam/erl_bif_info.c:852`).
///
/// DREAM's `process_info/2` list form only accepts atom keys. The 2-tuple
/// `{dictionary, Node}` is not an atom, so DREAM raises `badarg`.
///
/// ## Fix required
///
/// Extend `dreamvm-bif-erlang::process::bif_process_info` list-form dispatch
/// to handle `{dictionary, Key}` 2-tuple items. The response shape per OTP is:
///   `[{{dictionary, Key}, Value}]`
///
/// This also requires cross-process pdict read access from the BIF layer.
/// The pdict currently lives in the interpreter's `ProcessImpl` (layer 7).
/// Options:
///   (a) Expose a pdict snapshot via a scheduler-level API (like how
///       current_function is exposed), or
///   (b) Intercept `{dictionary, Key}` lookups in the interp dispatch path.
///
/// OTP source: `lib/runtime_tools/src/dbg.erl` -> `get_trace_session/1`
///             `erts/emulator/beam/erl_bif_info.c:852` (ERTS_PI_FLAG_KEY_TUPLE2).
#[test]
#[ignore = "blocked: process_info(Pid, [{dictionary, Key}]) 2-tuple item form \
            not implemented; dbg:tpl/4 -> dbg:get_trace_session/1 raises badarg. \
            Fix: extend list-form dispatch in bif_process_info to handle \
            {dictionary, Key} tuples with cross-process pdict read access."]
fn dbg_tracer_tpl_and_traced_call() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping dbg_tracer_tpl_and_traced_call: mise OTP 29.0.1 not installed");
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Boot kernel AC + logger.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the dbg probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let script = make_script(vec![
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
        // dbg:tracer/0 -- register tracer + session_create
        BootInstruction::Apply(ApplyEntry {
            module: atom("dbg"),
            function: atom("tracer"),
            args: vec![],
        }),
        // dbg:p(all, [call]) -- enable call tracing on all processes
        BootInstruction::Apply(ApplyEntry {
            module: atom("dbg"),
            function: atom("p"),
            args: vec![
                EtfTerm::Atom(atom("all")),
                EtfTerm::List {
                    elements: vec![EtfTerm::Atom(atom("call"))],
                    tail: Box::new(EtfTerm::Nil),
                },
            ],
        }),
        // dbg:tpl(lists, sort, 1, []) -- set trace pattern for lists:sort/1.
        //
        // BLOCKED: dbg:tpl/4 -> do_tp_on_nodes/4 -> get_trace_session(node())
        // -> process_info(ensure(), [{dictionary, node()}])
        // DREAM's process_info list form raises badarg on the 2-tuple item
        // {dictionary, node()} (only atom keys are accepted).
        //
        // OTP source: lib/runtime_tools/src/dbg.erl:558,650,657-660
        BootInstruction::Apply(ApplyEntry {
            module: atom("dbg"),
            function: atom("tpl"),
            args: vec![
                EtfTerm::Atom(atom("lists")),
                EtfTerm::Atom(atom("sort")),
                EtfTerm::Integer(1),
                EtfTerm::Nil, // empty match spec []
            ],
        }),
        // lists:sort([3,1,2]) -- trigger the traced call.
        // With both TRACE_CALLS and the sort/1 pattern set, this should emit
        // {trace, BootDriverPid, call, {lists, sort, [[3,1,2]]}} to the tracer.
        BootInstruction::Apply(ApplyEntry {
            module: atom("lists"),
            function: atom("sort"),
            args: vec![EtfTerm::List {
                elements: vec![
                    EtfTerm::Integer(3),
                    EtfTerm::Integer(1),
                    EtfTerm::Integer(2),
                ],
                tail: Box::new(EtfTerm::Nil),
            }],
        }),
    ]);

    let outcome = BootExecutor::new(&mut sched).run(&script);
    if let Err(e) = outcome {
        panic!(
            "dbg_tracer_tpl_and_traced_call: BootExecutor failed.\n\
             Error: {e}"
        );
    }

    // Assertion: dbg is registered.
    let dbg_atom = atoms.intern("dbg").expect("atom");
    match sched.process_table().whereis_name(&dbg_atom) {
        Some(RegName::Pid(pid)) => {
            assert!(
                sched.process_table().get(&pid).is_some(),
                "dbg server must remain alive"
            );
        }
        _ => panic!("dbg must be registered after dbg:tracer/0"),
    }
}
