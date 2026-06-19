//! observer_cli BIF-surface acceptance test (v0.6 Phase 12).
//!
//! Verifies the four BIF-surface fixes that unblock observer_cli startup:
//!
//! - **B1** -- `io:rows/0,1` and `io:columns/0,1` return `{error, enotsup}`
//!   instead of raising `undef`. observer_cli's `check_auto_row/0` calls
//!   `io:rows/0`; a headless node must return `{error, enotsup}`.
//!   OTP source: `lib/stdlib/src/io.erl::rows/0`.
//!
//! - **B2** -- `ets:info(NonexistentTable, Key)` returns the atom `undefined`
//!   instead of raising `badarg`. observer_cli's `render_menu/2` calls
//!   `ets:info(schema, owner)`; when the `schema` table does not exist OTP
//!   returns `undefined` and the guard falls through cleanly.
//!   OTP source: `erts/emulator/beam/erl_db.c::ets_info_2`.
//!
//! - **B3** -- `erlang:system_info({wordsize, internal|external})` dispatches
//!   correctly on the tuple-form key. Previously only atom keys were handled;
//!   the tuple form fell through to `badarg`.
//!   OTP source: `erts/emulator/beam/bif.c::system_info_1`.
//!
//! - **B4** -- six missing atom keys for `erlang:system_info/1`:
//!   `port_parallelism`, `multi_scheduling`, `kernel_poll`, `threads`,
//!   `system_architecture`, `alloc_util_allocators`. Used by
//!   `observer_cli_system:sys_info/1`.
//!   OTP source: `erts/emulator/beam/bif.c::system_info_1`.
//!
//! ## How this test works
//!
//! An Erlang fixture module (`observer_cli_bif_probe`) is compiled at test
//! time by the `mise`-pinned OTP 29.0.1 `erlc` into a unique tmp dir.  The
//! fixture exercises each fixed BIF with a pattern-match assertion: a
//! match failure propagates as an exception, which the Rust harness catches
//! and turns into a `panic!`. The fixture returns `ok` on success.
//!
//! The Scheduler is used directly (not the CLI binary) so the test is
//! hermetic and does not depend on the install path of `dreamvm-cli`.
//!
//! ## Known residual gap
//!
//! **B5** (`erlang:statistics(scheduler_wall_time)` always returns `undefined`)
//! is a known non-crash gap: observer_cli detects `undefined` and falls back
//! to a blank scheduler-usage bar.  The wall-time accumulators are not
//! updated by the scheduler loop at v0.6.  Backlog entry exists; out of scope
//! for this fix batch.
//!
//! OTP citation: OTP 29.0.1.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Locate the `mise`-pinned OTP 29.0.1 `erlc`.
fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home)
        .join(".local/share/mise/installs/erlang/29.0.1/bin/erlc")
        .to_path_buf();
    erlc.is_file().then_some(erlc)
}

/// Create a unique tmp dir tagged with `tag` + PID + timestamp.
fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-observer-cli-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

/// Compile `<name>.erl` from `src` into `dir` via `erlc`.
fn compile_erl(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let out = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .output()
        .expect("spawn erlc");
    assert!(
        out.status.success(),
        "erlc failed for {name}:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        dir.join(format!("{name}.beam")).is_file(),
        "{name}.beam must exist after erlc"
    );
}

/// Atom-lowering adapter for the scheduler's own atom table.
struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Build a scheduler with `dir` on the code path, lower + register
/// `<name>.beam`, spawn `<name>:run/0`, and drive to completion.
/// Returns the entry pid's exit value, or panics on exception / drain.
fn drive(dir: &Path, name: &str, max_slots: usize) -> Term {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let beam_path = dir.join(format!("{name}.beam"));
    let bytes =
        std::fs::read(&beam_path).unwrap_or_else(|e| panic!("read {}: {e}", beam_path.display()));
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse probe beam");
    let module: DreamModule = lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new())
        .expect("lower probe beam");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("{name}:run/0 raised: {err:?}");
            }
            RunResult::Drained => panic!("{name}:run/0 -- run queue drained"),
            _ => {}
        }
    }
    panic!("{name}:run/0 did not finish within {max_slots} slots");
}

/// Assert the return value is the atom `ok`.
fn assert_ok(v: Term, label: &str) {
    match v.view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("{label}: expected atom `ok`, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// B1: io:rows/0 returns {error, enotsup} instead of undef
// ---------------------------------------------------------------------------

/// B1 -- `io:rows/0` must return `{error, enotsup}` on a headless node.
///
/// observer_cli's `check_auto_row/0` pattern-matches:
///
/// ```erlang
/// case io:rows() of
///     {ok, _}    -> true;
///     {error, _} -> false
/// end
/// ```
///
/// C BEAM returns `{error, enotsup}` on a non-tty stdout. DREAM must match.
/// Before the B1 fix, DREAM raised `undef` (stdlib `io` not loaded), which
/// is uncaught and crashes observer_cli immediately.
///
/// OTP source: `lib/stdlib/src/io.erl::rows/0` -- sends `{get_geometry, rows}`
/// to the group_leader; headless returns `{error, enotsup}`.
#[test]
fn b1_io_rows_returns_error_enotsup() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("b1-io-rows");
    compile_erl(
        &erlc,
        &dir,
        "b1_io_rows_probe",
        "-module(b1_io_rows_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% io:rows/0 must return {error, enotsup} (headless terminal).\n\
             %% observer_cli:check_auto_row/0 pattern-matches on this.\n\
             {error, enotsup} = io:rows(),\n\
             %% io:columns/0 is the paired call -- same contract.\n\
             {error, enotsup} = io:columns(),\n\
             ok.\n",
    );
    let v = drive(&dir, "b1_io_rows_probe", 1000);
    assert_ok(v, "B1 io:rows/0");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// B2: ets:info(NonexistentTable, Key) returns undefined instead of badarg
// ---------------------------------------------------------------------------

/// B2 -- `ets:info(NonexistentTable, Key)` must return the atom `undefined`.
///
/// observer_cli's `render_menu/2`:
///
/// ```erlang
/// MnesiaTitle = case ets:info(schema, owner) of
///     undefined -> "";
///     _         -> "Mnesia(M)"
/// end
/// ```
///
/// When the `schema` table does not exist, OTP returns `undefined` and the
/// guard produces an empty string. Before B2, DREAM's `shim_info_2` mapped
/// `EtsError::NoSuchTable` to `badarg`, crashing the menu render.
///
/// OTP source: `erts/emulator/beam/erl_db.c::ets_info_2` -- returns
/// `am_undefined` for a missing table, not `badarg`.
#[test]
fn b2_ets_info_nonexistent_table_returns_undefined() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("b2-ets-info");
    compile_erl(
        &erlc,
        &dir,
        "b2_ets_info_probe",
        "-module(b2_ets_info_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% ets:info/2 for a non-existent named table must return undefined.\n\
             undefined = ets:info(no_such_table_xyz, owner),\n\
             undefined = ets:info(schema, owner),\n\
             %% ets:info/1 for a non-existent named table must also return undefined.\n\
             undefined = ets:info(no_such_table_xyz),\n\
             ok.\n",
    );
    let v = drive(&dir, "b2_ets_info_probe", 1000);
    assert_ok(v, "B2 ets:info nonexistent table");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// B3: erlang:system_info({wordsize, internal|external}) tuple-form dispatch
// ---------------------------------------------------------------------------

/// B3 -- `erlang:system_info({wordsize, internal|external})` must not raise
/// `badarg`. Observer_cli system tab calls both forms.
///
/// The dispatch in DREAM's `system_info/1` previously only handled atom-form
/// keys (`Repr::Atom`). Tuple-form keys (`{wordsize, internal}`) fell through
/// to `badarg`. The fix extends the dispatch arm to handle `Repr::Tuple`.
///
/// Both keys must return `8` (64-bit word size).
///
/// OTP source: `erts/emulator/beam/bif.c::system_info_1`,
/// case `am_wordsize` with tuple arg.
#[test]
fn b3_system_info_wordsize_tuple_key() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("b3-wordsize");
    compile_erl(
        &erlc,
        &dir,
        "b3_wordsize_probe",
        "-module(b3_wordsize_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% Both tuple-form keys must return an integer (8 on 64-bit).\n\
             Internal = erlang:system_info({wordsize, internal}),\n\
             External = erlang:system_info({wordsize, external}),\n\
             true = is_integer(Internal),\n\
             true = is_integer(External),\n\
             8 = Internal,\n\
             8 = External,\n\
             ok.\n",
    );
    let v = drive(&dir, "b3_wordsize_probe", 1000);
    assert_ok(v, "B3 system_info {wordsize, _} tuple key");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// B4: Missing system_info atom keys
// ---------------------------------------------------------------------------

/// B4 -- Six previously-missing `erlang:system_info/1` atom keys.
///
/// observer_cli's `get_stable_system_info/0` and
/// `observer_cli_system:sys_info/1` call these on startup:
///
/// | Key | Expected type |
/// |-----|---------------|
/// | `port_parallelism` | boolean atom |
/// | `multi_scheduling` | atom (`disabled` / `enabled`) |
/// | `kernel_poll` | boolean atom |
/// | `threads` | boolean atom |
/// | `system_architecture` | string (list) |
/// | `alloc_util_allocators` | list of atoms |
///
/// Before B4, all six raised `badarg` because the dispatch arm did not
/// include them. The fix adds them to `runtime_system_info.rs`.
///
/// OTP source: `erts/emulator/beam/bif.c::system_info_1`.
#[test]
fn b4_system_info_missing_atom_keys() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("b4-sysinfo");
    compile_erl(
        &erlc,
        &dir,
        "b4_sysinfo_probe",
        "-module(b4_sysinfo_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% port_parallelism: boolean atom\n\
             PP = erlang:system_info(port_parallelism),\n\
             true = is_atom(PP),\n\
             %% multi_scheduling: disabled | enabled | blocked | blocked_normal\n\
             MS = erlang:system_info(multi_scheduling),\n\
             true = is_atom(MS),\n\
             %% kernel_poll: boolean atom\n\
             KP = erlang:system_info(kernel_poll),\n\
             true = is_atom(KP),\n\
             %% threads: boolean atom\n\
             TH = erlang:system_info(threads),\n\
             true = is_atom(TH),\n\
             %% system_architecture: non-empty string\n\
             SA = erlang:system_info(system_architecture),\n\
             true = is_list(SA),\n\
             true = length(SA) > 0,\n\
             %% alloc_util_allocators: list (may be empty in DREAM)\n\
             AUA = erlang:system_info(alloc_util_allocators),\n\
             true = is_list(AUA),\n\
             ok.\n",
    );
    let v = drive(&dir, "b4_sysinfo_probe", 2000);
    assert_ok(v, "B4 system_info missing atom keys");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Combined: full observer_cli startup surface (B1 + B2 + B3 + B4)
// ---------------------------------------------------------------------------

/// Combined probe: all four B1-B4 fixes in a single fixture.
///
/// Mirrors the observer_cli startup path:
/// 1. `check_auto_row/0` -> `io:rows()` (B1)
/// 2. `render_menu/2` -> `ets:info(schema, owner)` (B2)
/// 3. `sys_info/1` -> `system_info({wordsize, internal})` (B3)
/// 4. `get_stable_system_info/0` -> six system_info atom keys (B4)
///
/// All assertions use pattern-match; a single failure propagates as an
/// exception and the Rust harness surfaces the exact failing term.
///
/// This is the regression anchor: any future regression in B1-B4 breaks
/// this test immediately.
#[test]
fn observer_cli_startup_surface_b1_b4() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("observer-cli-startup");
    compile_erl(
        &erlc,
        &dir,
        "observer_cli_startup_probe",
        "-module(observer_cli_startup_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% B1: io:rows/0 and io:columns/0 -- headless must return {error, enotsup}.\n\
             {error, enotsup} = io:rows(),\n\
             {error, enotsup} = io:columns(),\n\
             %% B2: ets:info/1,2 for non-existent table must return undefined.\n\
             undefined = ets:info(schema, owner),\n\
             undefined = ets:info(no_such_table_for_observer_cli, size),\n\
             undefined = ets:info(schema),\n\
             %% B3: system_info tuple-key dispatch.\n\
             8 = erlang:system_info({wordsize, internal}),\n\
             8 = erlang:system_info({wordsize, external}),\n\
             %% B4a: port_parallelism and multi_scheduling.\n\
             true = is_atom(erlang:system_info(port_parallelism)),\n\
             true = is_atom(erlang:system_info(multi_scheduling)),\n\
             %% B4b: kernel_poll and threads.\n\
             true = is_atom(erlang:system_info(kernel_poll)),\n\
             true = is_atom(erlang:system_info(threads)),\n\
             %% B4c: system_architecture (non-empty string).\n\
             SA = erlang:system_info(system_architecture),\n\
             true = is_list(SA) andalso SA =/= [],\n\
             %% B4d: alloc_util_allocators (list).\n\
             true = is_list(erlang:system_info(alloc_util_allocators)),\n\
             ok.\n",
    );
    let v = drive(&dir, "observer_cli_startup_probe", 3000);
    assert_ok(v, "observer_cli startup surface B1-B4");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// B6: process_info/1 omits registered_name for an unregistered process
// ---------------------------------------------------------------------------

/// B6 -- `erlang:process_info(Pid)` (the all-keys form) must OMIT the
/// `registered_name` entry entirely when the target process is not registered,
/// and the list must then begin with `current_function`. When the process IS
/// registered, `{registered_name, Name}` is the first entry.
///
/// `recon:info/1`, `observer_backend:procs_info/1`, and `etop` iterate the
/// `process_info/1` proplist. OTP runs the /1 form with `always_wrap = 0`, so
/// `process_info_bif` `continue`s past the `am_registered_name` slot when its
/// value is `[]` (nil). DREAM previously emitted a spurious
/// `{registered_name, []}` for every unregistered process, a shape ops tooling
/// never sees on C BEAM.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::process_info_bif` -- the
/// `is_nil(part_res[ix])` -> `continue` arm, plus the `ERTS_PI_FLAG_ALWAYS_WRAP`
/// rationale comment. OTP 29.0.1 differential: an unregistered process's
/// `process_info/1` key list begins with `current_function`; a registered one
/// begins with `registered_name`.
#[test]
fn process_info_1_registered_name_shape_matches_otp() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("pi1-regname");
    compile_erl(
        &erlc,
        &dir,
        "pi1_regname_probe",
        "-module(pi1_regname_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% Unregistered: registered_name must be ABSENT; list begins with\n\
             %% current_function (matches C BEAM's always_wrap=0 skip).\n\
             Keys = [K || {K, _} <- erlang:process_info(self())],\n\
             false = lists:member(registered_name, Keys),\n\
             current_function = hd(Keys),\n\
             %% Registered: registered_name is the FIRST entry.\n\
             true = register(pi1_regname_self, self()),\n\
             Keys2 = [K || {K, _} <- erlang:process_info(self())],\n\
             registered_name = hd(Keys2),\n\
             ok.\n",
    );
    let v = drive(&dir, "pi1_regname_probe", 3000);
    assert_ok(v, "B6 process_info/1 registered_name shape");
    let _ = std::fs::remove_dir_all(&dir);
}
