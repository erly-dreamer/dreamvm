#![cfg(feature = "beam")]

//! Stdlib auto-load verification sweep (v0.6 backlog item).
//!
//! Checks that OTP stdlib pure-Erlang modules auto-load correctly from the
//! OTP ebin dir when placed on the code path. For each module a small smoke
//! fixture is compiled at test time, the OTP ebin dir is added to the
//! scheduler's code path, and the fixture is driven to completion.
//!
//! The tests are arranged in three groups:
//!
//! **Part A** -- basic data-structure + utility modules:
//!   `gb_trees`, `gb_sets`, `digraph`, `digraph_utils`, `queue`,
//!   `io_lib`, `filename`, `base64`, `uri_string`, `sets`, `xmerl`.
//!
//! **Part B** -- OTP 27+/29 new modules:
//!   `stdlib:json` (OTP 27+), `stdlib:graph` (OTP 29+).
//!
//! **Part C** -- kernel modules:
//!   `kernel:trace` (OTP 27+ session-scoped trace API).
//!
//! Modules that crash document the failure reason as a Rust comment above
//! the `#[ignore]` tag so a future agent sees exactly what to fix without
//! re-running.
//!
//! ## Design
//!
//! Each test:
//! 1. Checks `erlc` is on the mise path; skips cleanly if absent.
//! 2. Compiles a small `<mod>_smoke.erl` to a unique tmp dir.
//! 3. Builds a [`Scheduler`] with the OTP stdlib ebin + xmerl ebin (where
//!    needed) added to the code path ahead of the tmp dir.
//! 4. Registers only the smoke module; the stdlib module auto-loads on demand.
//! 5. Drives the scheduler until the entry process exits or raises.
//! 6. Asserts `ok` (or a specific known atom) was returned.
//!
//! Where a module requires ETS (digraph, graph) the scheduler is used in its
//! full form (run_scheduled path) so the ETS registry is live.
//!
//! OTP reference: OTP 29.0.5 stdlib-8.0, xmerl-2.2.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term as EtfTerm;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Locate `erlc` in the pinned OTP installation.
fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

/// Locate `escript` in the selected OTP installation.
fn escript_path() -> Option<PathBuf> {
    let escript = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("escript")
        .ok()?;
    escript.is_file().then_some(escript)
}

fn otp_app_ebin(app: &str) -> PathBuf {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .and_then(|otp| otp.app_ebin(app))
        .expect("required OTP application must be installed")
}

/// Locate the selected OTP installation's stdlib ebin directory.
fn stdlib_ebin() -> PathBuf {
    otp_app_ebin("stdlib")
}

/// Locate the selected OTP installation's xmerl ebin directory.
fn xmerl_ebin() -> PathBuf {
    otp_app_ebin("xmerl")
}

/// Locate the selected OTP installation's kernel ebin directory.
fn kernel_ebin() -> PathBuf {
    otp_app_ebin("kernel")
}

/// Compile `<name>.erl` from `src` into `dir` via `erlc`.
fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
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

/// Create a unique tmp dir tagged with `tag` + PID + timestamp.
fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-stdlib-smoke-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

/// Outcome of driving the entry process to a terminal state.
#[derive(Debug)]
enum Outcome {
    /// Process exited normally with a value.
    Exited(EtfTerm),
    /// Process raised an exception.
    Raised(String),
    /// Run queue drained with no exit.
    Drained,
}

/// Build a scheduler with `extra_paths` on the code path (in order),
/// lower + register the smoke module at `dir/<name>.beam`, spawn
/// `<name>:run/0`, and drive up to `max_slots` steps.
///
/// `extra_paths` are added in the order given; the smoke dir is always last
/// (auto-load finds stdlib before smoke).
fn drive_smoke(dir: &Path, name: &str, extra_paths: &[PathBuf], max_slots: usize) -> Outcome {
    // Loaded lists.beam contains NIF stubs for the native key-search family.
    // Retain its selected providers before constructing or lowering BIF tables.
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");

    // Register lists + maps (harness baseline; many stdlib modules need them).
    for mod_name in &["lists", "maps"] {
        // Try to load from the stdlib ebin (they're on the code path we're
        // about to add, but register eagerly so the BIF table resolves).
        let beam = stdlib_ebin().join(format!("{mod_name}.beam"));
        if beam.is_file()
            && let Ok(bytes) = std::fs::read(&beam)
            && let Ok(repr) = dreamvm_loader::parse_beam(&bytes)
            && let Ok(module) = lower(&repr, &BifTable::new())
        {
            sched
                .activate_portable_module(Arc::new(module))
                .expect("stdlib support module activates");
        }
    }

    // Code paths: stdlib + any extras (xmerl, kernel, ...) + the smoke dir.
    for p in extra_paths {
        sched.code_path_mut().add_pathz(p.to_path_buf());
    }
    sched.code_path_mut().add_pathz(stdlib_ebin());
    // ERTS ships interpreted erlang wrappers such as list_to_integer/1;
    // their bodies call the selected erts_internal providers retained above.
    sched.code_path_mut().add_pathz(otp_app_ebin("erts"));
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    // Lower and register the smoke module.
    let bytes = std::fs::read(dir.join(format!("{name}.beam"))).expect("read smoke .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse smoke .beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower smoke .beam");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("smoke fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut idle_parks = 0;
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                let value = dreamvm_etf::owned_to_etf(value)
                    .expect("selected stdlib smoke result projects to ETF");

                return Outcome::Exited(value);
            }
            RunResult::Exception(pid, err) if pid == entry => {
                return Outcome::Raised(match err {
                    dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                        let (class, flags, reason, stacktrace) = exception.into_parts();
                        format!(
                            "class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
                            dreamvm_etf::owned_to_etf(reason),
                            dreamvm_etf::owned_to_etf(stacktrace),
                        )
                    }
                    other => format!("{other:?}"),
                });
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                if idle_parks > 500 {
                    return Outcome::Drained;
                }
            }
            _ => idle_parks = 0,
        }
    }
    Outcome::Drained
}

/// Assert the outcome is `ok` (the atom).
fn assert_ok(outcome: Outcome, label: &str) {
    match outcome {
        Outcome::Exited(v) => match &v {
            EtfTerm::Atom(a) if a.as_str() == "ok" => {}
            other => panic!("{label}: expected atom `ok`, got {other:?}"),
        },
        Outcome::Raised(e) => panic!("{label}: process raised: {e}"),
        Outcome::Drained => panic!("{label}: run queue drained with no exit"),
    }
}

// ---------------------------------------------------------------------------
// Part A: gb_trees
// ---------------------------------------------------------------------------

/// `gb_trees` smoke: `from_orddict/1`, `lookup/2`.
/// Pure Erlang; no ETS. Should auto-load and pass immediately.
#[test]
fn gb_trees_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("gb-trees");
    compile(
        &erlc,
        &dir,
        "gb_trees_smoke",
        "-module(gb_trees_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             T = gb_trees:from_orddict([{1, a}, {2, b}, {3, c}]),\n\
             {value, a} = gb_trees:lookup(1, T),\n\
             {value, b} = gb_trees:lookup(2, T),\n\
             none = gb_trees:lookup(99, T),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "gb_trees_smoke", &[], 1000);
    assert_ok(outcome, "gb_trees");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: gb_sets
// ---------------------------------------------------------------------------

/// `gb_sets` smoke: `from_list/1`, `is_member/2`, `size/1`.
/// Pure Erlang; no ETS.
#[test]
fn gb_sets_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("gb-sets");
    compile(
        &erlc,
        &dir,
        "gb_sets_smoke",
        "-module(gb_sets_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             S = gb_sets:from_list([a, b, c, a]),\n\
             true = gb_sets:is_member(a, S),\n\
             false = gb_sets:is_member(z, S),\n\
             3 = gb_sets:size(S),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "gb_sets_smoke", &[], 1000);
    assert_ok(outcome, "gb_sets");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: digraph
// ---------------------------------------------------------------------------

/// `digraph` smoke: `new/0`, `add_vertex/1`, `add_edge/3`, `vertices/1`.
/// Uses ETS internally (bag + set tables). Requires the scheduler's ETS
/// registry, which `drive_smoke`'s `Scheduler::new` provides.
///
/// Known cliff: digraph calls `ets:new/2` with `[set, private]` and
/// `[bag, private]`, then inserts + looks up. If DREAM's ETS is missing any
/// of those operations this test will raise.
#[test]
fn digraph_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("digraph");
    compile(
        &erlc,
        &dir,
        "digraph_smoke",
        "-module(digraph_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             G = digraph:new(),\n\
             V1 = digraph:add_vertex(G),\n\
             V2 = digraph:add_vertex(G),\n\
             _E = digraph:add_edge(G, V1, V2),\n\
             [V1, V2] = lists:sort(digraph:vertices(G)),\n\
             true = digraph:delete(G),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "digraph_smoke", &[], 5000);
    assert_ok(outcome, "digraph");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: digraph_utils
// ---------------------------------------------------------------------------

/// `digraph_utils` smoke: `topsort/1` on an acyclic graph.
/// Depends on `digraph` (via ETS) + `lists`.
#[test]
fn digraph_utils_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("digraph-utils");
    compile(
        &erlc,
        &dir,
        "digraph_utils_smoke",
        "-module(digraph_utils_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             G = digraph:new([acyclic]),\n\
             A = digraph:add_vertex(G, a),\n\
             B = digraph:add_vertex(G, b),\n\
             C = digraph:add_vertex(G, c),\n\
             digraph:add_edge(G, A, B),\n\
             digraph:add_edge(G, B, C),\n\
             Sorted = digraph_utils:topsort(G),\n\
             [a, b, c] = Sorted,\n\
             digraph:delete(G),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "digraph_utils_smoke", &[], 5000);
    assert_ok(outcome, "digraph_utils");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: queue
// ---------------------------------------------------------------------------

/// `queue` smoke: `new/0`, `in/2`, `out/1`, `is_empty/1`.
/// Pure Erlang; no ETS.
#[test]
fn queue_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("queue");
    compile(
        &erlc,
        &dir,
        "queue_smoke",
        "-module(queue_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             Q0 = queue:new(),\n\
             true = queue:is_empty(Q0),\n\
             Q1 = queue:in(a, Q0),\n\
             Q2 = queue:in(b, Q1),\n\
             {{value, a}, Q3} = queue:out(Q2),\n\
             {{value, b}, Q4} = queue:out(Q3),\n\
             true = queue:is_empty(Q4),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "queue_smoke", &[], 1000);
    assert_ok(outcome, "queue");
    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// Part A: io_lib
// ===========================================================================

/// `io_lib` smoke: padded explicit-base integer formatting.
///
/// This pins the v0.6 parity repro from the backlog:
/// `io_lib:format("~2.16.0b", [130])` must return `"82"`. OTP routes that
/// control through `io_lib_format:unprefixed_integer/6` and then
/// `erlang:integer_to_list/2`, so this test exercises the real OTP
/// `io_lib.beam` autoload path plus DREAM's arity-2 integer conversion BIF.
#[test]
fn io_lib_based_integer_format_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("io-lib-based-integer-format");
    compile(
        &erlc,
        &dir,
        "io_lib_based_integer_format_smoke",
        "-module(io_lib_based_integer_format_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             \"82\" = lists:flatten(io_lib:format(\"~2.16.0b\", [130])),\n\
             \"00FF\" = lists:flatten(io_lib:format(\"~4.16.0B\", [255])),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "io_lib_based_integer_format_smoke", &[], 2000);
    assert_ok(outcome, "io_lib_based_integer_format");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: filename
// ---------------------------------------------------------------------------

/// `filename` smoke: `basename/1`, `dirname/1`, `join/1`, `extension/1`.
/// Pure Erlang; uses binary pattern matching internally.
///
/// Known cliff: `filename` uses `unicode` module for some paths. The
/// basic operations (basename/dirname/join) are pure ASCII and avoid
/// the unicode path.
#[test]
fn filename_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("filename");
    compile(
        &erlc,
        &dir,
        "filename_smoke",
        "-module(filename_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             <<\"bar.txt\">> = filename:basename(<<\"/foo/bar.txt\">>),\n\
             <<\"/foo\">> = filename:dirname(<<\"/foo/bar.txt\">>),\n\
             <<\".txt\">> = filename:extension(<<\"bar.txt\">>),\n\
             <<\"/a/b/c\">> = filename:join([<<\"/a\">>, <<\"b\">>, <<\"c\">>]),\n\
             ok.\n",
    );
    // filename:basename/1 on binaries calls os:type/0 (from kernel); add kernel ebin.
    let outcome = drive_smoke(&dir, "filename_smoke", &[kernel_ebin()], 2000);
    assert_ok(outcome, "filename");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: base64
// ---------------------------------------------------------------------------

/// `base64` smoke: `encode/1`, `decode/1` round-trip.
/// Pure Erlang in OTP 29 (was a NIF in older OTPs).
///
/// Known cliff: `base64.beam` in OTP 29 uses `bs_match` / `bs_create_bin`
/// for the binary-pattern-match encode/decode path. If DREAM's binary
/// opcode coverage is incomplete this will surface a
/// `UnsupportedInstruction` on an unaligned-binary arm.
#[test]
fn base64_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("base64");
    compile(
        &erlc,
        &dir,
        "base64_smoke",
        "-module(base64_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             Enc = base64:encode(<<\"hello world\">>),\n\
             <<\"hello world\">> = base64:decode(Enc),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "base64_smoke", &[], 2000);
    assert_ok(outcome, "base64");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------

/// `base64` + `binary` hex differential: drive the real OTP 29.0.5 `base64.beam`
/// and `binary.beam` bytecode on DREAM and assert byte-for-byte against OTP
/// golden values captured with `mise exec -- escript`.
///
/// Both modules are pure Erlang in OTP 29 (base64 was a NIF in older releases),
/// so any divergence here is a *VM* (bytecode-execution) bug, not a wrapper bug.
/// Each line in the program below is a golden-equality match; a divergence makes
/// the inner pattern-match raise `badmatch`, surfacing as a non-`ok` outcome.
///
/// Coverage:
/// - `base64:encode/1` over lengths 1..6 -- `=`/`==` padding placement,
///   and the high-bit `<<255,254,253>>` (standard `+/` alphabet -> `//79`).
/// - `base64:encode/2` -- `#{padding => false}` (no trailing `=`) and
///   `#{mode => urlsafe}` (the `-_` alphabet: `__79`, `_7_v`).
/// - `base64:decode/1,2` round-trip incl. urlsafe.
/// - `base64:mime_decode/1` skipping non-alphabet bytes (`\n`, space).
/// - `base64:encode_to_string/1`.
/// - `base64:decode/1` error shape: bad alphabet char and bad length both
///   raise `error:_` (OTP 26+ contract; verified against OTP 29).
/// - `binary:encode_hex/1` (uppercase default), `/2` (`lowercase`/`uppercase`).
/// - `binary:decode_hex/1` accepting both cases; odd-length and non-hex both
///   raise `error:_`.
///
/// OTP 29.0.5 oracle (`base64:encode(<<"f">>)` -> `<<"Zg==">>`, etc.) captured
/// 2026-06. This probe found NO base64/hex VM divergence -- DREAM reproduces OTP
/// exactly. It guards against a future regression in the binary
/// pattern-match/`bs_create_bin` opcodes those modules lean on.
#[test]
fn base64_and_binary_hex_match_otp() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("b64hex");
    compile(
        &erlc,
        &dir,
        "b64hex_smoke",
        "-module(b64hex_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             <<\"Zg==\">> = base64:encode(<<\"f\">>),\n\
             <<\"Zm8=\">> = base64:encode(<<\"fo\">>),\n\
             <<\"Zm9v\">> = base64:encode(<<\"foo\">>),\n\
             <<\"Zm9vYg==\">> = base64:encode(<<\"foob\">>),\n\
             <<\"Zm9vYmE=\">> = base64:encode(<<\"fooba\">>),\n\
             <<\"Zm9vYmFy\">> = base64:encode(<<\"foobar\">>),\n\
             <<\"//79\">> = base64:encode(<<255,254,253>>),\n\
             <<\"Zg\">> = base64:encode(<<\"f\">>, #{padding => false}),\n\
             <<\"__79\">> = base64:encode(<<255,254,253>>, #{mode => urlsafe}),\n\
             <<\"_7_v\">> = base64:encode(<<255,191,239>>, #{mode => urlsafe}),\n\
             <<255,254,253>> = base64:decode(<<\"//79\">>),\n\
             <<255,254,253>> = base64:decode(<<\"__79\">>, #{mode => urlsafe}),\n\
             <<\"foobar\">> = base64:mime_decode(<<\"Zm9v\\nYmFy\\n\">>),\n\
             <<\"foobar\">> = base64:mime_decode(<<\"Zm 9v Ym Fy\">>),\n\
             \"Zm9vYmFy\" = base64:encode_to_string(<<\"foobar\">>),\n\
             ok = try base64:decode(<<\"Zm9!\">>), bad catch error:_ -> ok end,\n\
             ok = try base64:decode(<<\"Zm9\">>), bad catch error:_ -> ok end,\n\
             <<\"48656C6C6F\">> = binary:encode_hex(<<\"Hello\">>),\n\
             <<\"48656c6c6f\">> = binary:encode_hex(<<\"Hello\">>, lowercase),\n\
             <<\"48656C6C6F\">> = binary:encode_hex(<<\"Hello\">>, uppercase),\n\
             <<\"Hello\">> = binary:decode_hex(<<\"48656C6C6F\">>),\n\
             <<\"Hello\">> = binary:decode_hex(<<\"48656c6c6f\">>),\n\
             ok = try binary:decode_hex(<<\"abc\">>), bad catch error:_ -> ok end,\n\
             ok = try binary:decode_hex(<<\"zz\">>), bad catch error:_ -> ok end,\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "b64hex_smoke", &[], 5000);
    assert_ok(outcome, "base64_and_binary_hex");
    let _ = std::fs::remove_dir_all(&dir);
}

// Part A: uri_string
// ---------------------------------------------------------------------------

/// `uri_string` smoke: `parse/1`.
/// Pure Erlang; uses binary pattern matching + unicode module.
///
/// The original ignore was "bs_match utf8 command not lowered", but with
/// OTP 29.0.5 the compiler emits standalone `bs_get_utf8` opcodes rather
/// than utf8 commands inside `bs_match` command lists. The blocking issue
/// for this test was `erlang:split_binary/2` missing from DREAM's BIF table.
/// Both issues are now fixed: `BsMatchCommand::Utf8/Utf16/Utf32` added for
/// forward-compat, and `erlang:split_binary/2` implemented in stdlib.rs.
#[test]
fn uri_string_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("uri-string");
    compile(
        &erlc,
        &dir,
        "uri_string_smoke",
        "-module(uri_string_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             Map = uri_string:parse(<<\"https://example.com/path?k=v\">>),\n\
             <<\"https\">> = maps:get(scheme, Map),\n\
             <<\"example.com\">> = maps:get(host, Map),\n\
             <<\"/path\">> = maps:get(path, Map),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "uri_string_smoke", &[], 3000);
    assert_ok(outcome, "uri_string");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: sets (OTP 24+)
// ---------------------------------------------------------------------------

/// `sets` smoke (OTP 24+ map-backed implementation):
/// `new/1`, `add_element/2`, `is_element/2`, `size/1`.
/// Pure Erlang; uses maps internally in OTP 24+.
#[test]
fn sets_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("sets");
    compile(
        &erlc,
        &dir,
        "sets_smoke",
        "-module(sets_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             S0 = sets:new([{version, 2}]),\n\
             S1 = sets:add_element(a, S0),\n\
             S2 = sets:add_element(b, S1),\n\
             S3 = sets:add_element(a, S2),\n\
             true = sets:is_element(a, S3),\n\
             false = sets:is_element(z, S3),\n\
             2 = sets:size(S3),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "sets_smoke", &[], 1000);
    assert_ok(outcome, "sets");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: xmerl
// ---------------------------------------------------------------------------

/// `xmerl` smoke: `xmerl_scan:string/1` on a minimal XML fragment.
///
/// xmerl auto-loads many helper modules (`xmerl_scan`, `xmerl_lib`, etc.).
/// `xmerl_scan` calls `file:get_cwd/0` early in its initialisation. In OTP
/// that routes to `gen_server:call(file_server_2, get_cwd)`, but DREAM's
/// `dispatch_file_bif` intercept short-circuits `file:get_cwd/0` to the native
/// `prim_file:get_cwd/0` BIF, so it never reaches `file_server_2`. With that
/// intercept in place the dependency this test's old `#[ignore]` named is gone,
/// and the xmerl autoload + scan path runs to completion in a bare scheduler.
#[test]
fn xmerl_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("xmerl");
    // Use erlc include path for xmerl.hrl so we can match on the record.
    // Alternatively, match on the tuple shape (xmlElement is a record = tagged tuple).
    // xmlElement record tag is `xmlElement` (the atom); element 2 is the name.
    compile(
        &erlc,
        &dir,
        "xmerl_smoke",
        "-module(xmerl_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             {Elem, _Rest} = xmerl_scan:string(\"<foo/>\"),\n\
             xmlElement = element(1, Elem),\n\
             foo = element(2, Elem),\n\
             ok.\n",
    );
    // xmerl is in a separate lib dir; add both xmerl + stdlib ebins.
    let outcome = drive_smoke(&dir, "xmerl_smoke", &[xmerl_ebin(), kernel_ebin()], 10000);
    assert_ok(outcome, "xmerl");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: xmerl differential -- record trees, XPath, error shapes vs C BEAM
// ---------------------------------------------------------------------------

/// The shared xmerl exercise body. Both the OTP oracle (run via `escript`) and
/// the DREAM smoke module embed THIS EXACT logic so the only variable is the VM.
///
/// It returns `term_to_binary({Scans, Xp, Errs})` -- the full record trees, the
/// XPath node lists, and the malformed-input error shapes -- as a single ETF
/// binary. Byte-equality of the two ETF blobs proves DREAM's interpreter built
/// the same xmerl records, attributes, namespaces, entity expansions, CDATA,
/// comments, PIs, mixed content, XPath matches and `{fatal,_}` error tuples as
/// C BEAM, down to every field.
///
/// `{xmlbase, "fixed"}` pins the otherwise cwd-derived `xmlElement.xmlbase`
/// field so the oracle is environment-independent.
const XMERL_BODY: &str = "\
    scan(Xml) -> xmerl_scan:string(Xml, [{xmlbase, \"fixed\"}]).\n\
    \n\
    cases() ->\n\
        [{nested,     \"<a><b>hi</b><c>yo</c></a>\"},\n\
         {attrs,      \"<a x=\\\"1\\\" y=\\\"two\\\">t</a>\"},\n\
         {self_close, \"<foo/>\"},\n\
         {cdata,      \"<a><![CDATA[<raw> & stuff]]></a>\"},\n\
         {comment,    \"<a><!-- c -->x</a>\"},\n\
         {pi,         \"<a><?target data?>x</a>\"},\n\
         {entity_amp, \"<a>x &amp; y &lt; z</a>\"},\n\
         {entity_dec, \"<a>&#65;&#66;</a>\"},\n\
         {entity_hex, \"<a>&#x41;&#x42;</a>\"},\n\
         {mixed,      \"<a>t1<b>inner</b>t2</a>\"},\n\
         {ws,         \"<a>  spaced  </a>\"},\n\
         {namespace,  \"<a xmlns:ns=\\\"http://x\\\"><ns:b>q</ns:b></a>\"},\n\
         {prolog,     \"<?xml version=\\\"1.0\\\"?><a>p</a>\"}].\n\
    \n\
    payload() ->\n\
        Scans = [{Name, (catch scan(Xml))} || {Name, Xml} <- cases()],\n\
        {Root, _} = scan(\"<r><x id=\\\"1\\\">A</x><x id=\\\"2\\\">B</x><y>C</y></r>\"),\n\
        Xp = [{all_x,  xmerl_xpath:string(\"//x\", Root)},\n\
              {root_x, xmerl_xpath:string(\"/r/x\", Root)},\n\
              {attr,   xmerl_xpath:string(\"//x/@id\", Root)},\n\
              {pred1,  xmerl_xpath:string(\"//x[1]\", Root)},\n\
              {predv,  xmerl_xpath:string(\"//x[@id='2']\", Root)},\n\
              {text,   xmerl_xpath:string(\"//x/text()\", Root)},\n\
              {count,  xmerl_xpath:string(\"count(//x)\", Root)}],\n\
        Errs = [{unclosed, (catch xmerl_scan:string(\"<a><b></a>\", [{quiet,true},{xmlbase,\"fixed\"}]))},\n\
                {badent,   (catch xmerl_scan:string(\"<a>&nope;</a>\", [{quiet,true},{xmlbase,\"fixed\"}]))}],\n\
        term_to_binary({Scans, Xp, Errs}).\n";

/// Drive the OTP oracle: run the shared body under `escript`, write the raw ETF
/// to a file (raw bytes can't go through `io:put_chars` on the unicode device),
/// and return those bytes.
fn xmerl_oracle_etf(escript: &Path, dir: &Path) -> Vec<u8> {
    let etf_path = dir.join("oracle.etf");
    let src = format!(
        "-module(xmerl_oracle).\n\
         -export([main/1]).\n\
         -compile(nowarn_deprecated_catch).\n\
         main([Out]) -> ok = file:write_file(Out, payload()).\n\
         {XMERL_BODY}"
    );
    let erl = dir.join("xmerl_oracle.erl");
    std::fs::write(&erl, src).expect("write oracle .erl");
    let out = Command::new(escript)
        .arg(&erl)
        .arg(&etf_path)
        .output()
        .expect("spawn escript oracle");
    assert!(
        out.status.success(),
        "escript oracle failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(&etf_path).expect("read oracle ETF")
}

/// Extract the raw bytes of a binary `Term` returned by the entry process.
fn expect_binary(outcome: Outcome, label: &str) -> Vec<u8> {
    match outcome {
        Outcome::Exited(v) => match &v {
            EtfTerm::Binary(b) => b.clone(),
            other => panic!("{label}: expected a binary, got {other:?}"),
        },
        Outcome::Raised(e) => panic!("{label}: process raised: {e}"),
        Outcome::Drained => panic!("{label}: run queue drained with no exit"),
    }
}

/// `xmerl` differential: parse 13 XML shapes + 7 XPath queries + 2 malformed
/// inputs through DREAM's interpreter and assert the `term_to_binary` of the
/// full result is byte-identical to OTP's. This is the real-OTP-app oracle:
/// xmerl is pure Erlang, so any divergence is a VM bug, not an app gap.
#[test]
fn xmerl_differential() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let Some(escript) = escript_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 escript not installed");
        return;
    };
    let dir = unique_tmpdir("xmerl-diff");

    // OTP oracle ETF.
    let oracle = xmerl_oracle_etf(&escript, &dir);
    assert!(!oracle.is_empty(), "oracle ETF must be non-empty");

    // DREAM: same body, but run/0 RETURNS the binary so the harness can read it.
    let src = format!(
        "-module(xmerl_diff).\n\
         -export([run/0]).\n\
         -compile(nowarn_deprecated_catch).\n\
         run() -> payload().\n\
         {XMERL_BODY}"
    );
    let erl = dir.join("xmerl_diff.erl");
    std::fs::write(&erl, &src).expect("write dream .erl");
    let out = Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&erl)
        .output()
        .expect("spawn erlc");
    assert!(
        out.status.success(),
        "erlc failed for xmerl_diff:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let outcome = drive_smoke(&dir, "xmerl_diff", &[xmerl_ebin(), kernel_ebin()], 200_000);
    let dream = expect_binary(outcome, "xmerl_differential");

    assert_eq!(
        dream,
        oracle,
        "xmerl ETF diverged: DREAM produced different xmerl record trees / XPath \
         results / error shapes than C BEAM. DREAM={} bytes, OTP={} bytes.",
        dream.len(),
        oracle.len()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part B: stdlib:json (OTP 27+)
// ---------------------------------------------------------------------------

/// `json` smoke (OTP 27+): `encode/1`, `decode/1`.
/// Pure Erlang; uses binary pattern matching + unicode module.
///
/// Known cliffs:
/// - `json:encode/1` produces iodata (nested iolist), not a flat binary.
///   `iolist_to_binary/1` is required to materialise the result.
/// - `json:decode/1` uses `bs_match` for UTF-8 scanning.
#[test]
fn json_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("json");
    compile(
        &erlc,
        &dir,
        "json_smoke",
        "-module(json_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             Encoded = iolist_to_binary(json:encode(42)),\n\
             <<\"42\">> = Encoded,\n\
             42 = json:decode(<<\"42\">>),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "json_smoke", &[], 3000);
    assert_ok(outcome, "json");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `json` smoke -- map encode + decode round-trip (exercising the map path).
///
/// `json:do_encode_map/2` uses a map comprehension (`Key := Value <- Map`),
/// which the OTP 26+ compiler lowers to `erts_internal:mc_iterator/1` +
/// `mc_refill/1`. The real BIFs landed in `dreamvm-bif-maps`
/// (commit `67afba9`); this test pins map encode + decode round-trip
/// behaviour against that path.
#[test]
fn json_map_roundtrip() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("json-map");
    compile(
        &erlc,
        &dir,
        "json_map_roundtrip",
        "-module(json_map_roundtrip).\n\
         -export([run/0]).\n\
         run() ->\n\
             Map = #{<<\"key\">> => 1},\n\
             Enc = iolist_to_binary(json:encode(Map)),\n\
             #{<<\"key\">> := 1} = json:decode(Enc),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "json_map_roundtrip", &[], 3000);
    assert_ok(outcome, "json map roundtrip");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `json:decode/1` -- non-ASCII JSON unicode escape (`é` -> <<195, 169>>).
///
/// OTP 27 `json:decode/1` decodes `\uXXXX` escape sequences by calling
/// `hex_to_int/4` to get a codepoint, then constructing `<<SAcc/binary, CP/utf8>>`
/// (binary *construction* with `/utf8`). The input itself is all ASCII; no
/// `bs_match utf8` is needed.
///
/// This test verifies DREAM can handle this path end-to-end:
///   json:decode(<<"\"é\"">>) == <<195, 169>>   (UTF-8 for U+00E9 = 'e with acute')
///
/// The backlog entry "Non-ASCII `bs_match utf8` in `json:decode`" referred to
/// decoding a JSON string whose source bytes contain literal multi-byte UTF-8
/// characters in the *input* binary (not `\uXXXX` escape sequences). That path
/// uses the `utf8t/utf8s` lookup tables, not `Char/utf8` bit-syntax matching.
/// This test exercises the escape-to-codepoint path which is distinct.
#[test]
fn json_decode_unicode_escape() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("json-unicode");
    // The Erlang source contains the literal JSON bytes: "é"
    // In Erlang binary notation: <<34, 92, 117, 48, 48, 101, 57, 34>>
    // After json:decode this must equal <<195, 169>> (UTF-8 for U+00E9).
    compile(
        &erlc,
        &dir,
        "json_decode_unicode_escape",
        "-module(json_decode_unicode_escape).\n\
         -export([run/0]).\n\
         run() ->\n\
             Input = <<34, 92, 117, 48, 48, 101, 57, 34>>,\n\
             <<195, 169>> = json:decode(Input),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "json_decode_unicode_escape", &[], 3000);
    assert_ok(outcome, "json decode unicode escape");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part B: stdlib:graph (OTP 29)
// ---------------------------------------------------------------------------

/// `graph` smoke (OTP 29): `new/0`, `add_vertex/2`, `add_edge/4`,
/// `vertices/1`.
///
/// `graph` is OTP 29's new functional (immutable) graph module, distinct
/// from the ETS-backed `digraph`. It uses maps and `sets` internally.
///
/// Known cliff: `graph` uses `sets:new([{version,2}])`, `sets:add_element`,
/// `ordsets`, and `maps` heavily. Functionally pure; no ETS.
#[test]
fn graph_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("graph");
    // graph:add_vertex/2 and add_edge/4 return the updated graph (immutable style).
    // add_vertex/1 (auto-id) returns {vertex(), graph()}.
    compile(
        &erlc,
        &dir,
        "graph_smoke",
        "-module(graph_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             G0 = graph:new(),\n\
             G1 = graph:add_vertex(G0, a),\n\
             G2 = graph:add_vertex(G1, b),\n\
             G3 = graph:add_edge(G2, a, b, label),\n\
             Vs = lists:sort(graph:vertices(G3)),\n\
             [a, b] = Vs,\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "graph_smoke", &[], 3000);
    assert_ok(outcome, "graph");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part C: kernel:trace (OTP 27+ session API)
// ---------------------------------------------------------------------------

/// `kernel:trace` smoke (OTP 27+): `session_create/3`, `process/4`,
/// `function/4`, `session_destroy/1`.
///
/// The `trace` module lives in the kernel ebin (not stdlib). It auto-loads
/// and delegates to `erts_internal:trace_session_create/3`,
/// `erts_internal:trace/4`, `erts_internal:trace_pattern/4`, and
/// `erts_internal:trace_session_destroy/1`.
///
/// This test verifies the OTP 27+ session API round-trip:
/// 1. `session_create` returns a session handle without crashing.
/// 2. `process/4` sets call tracing on the calling process (returns 1).
/// 3. `function/4` sets a call-trace pattern (returns 1).
/// 4. `session_destroy` tears down the session (returns `true`).
///
/// Session isolation (multiple independent sessions) is deferred to a
/// follow-on v0.7 chunk. This test confirms the API surface works end-to-end.
///
/// OTP source: `kernel/src/trace.erl` (OTP 27.0+).
#[test]
fn kernel_trace_session_smoke() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("kernel-trace-session");
    compile(
        &erlc,
        &dir,
        "kernel_trace_session_smoke",
        "-module(kernel_trace_session_smoke).\n\
         -export([run/0]).\n\
         run() ->\n\
             Tracer = self(),\n\
             Session = trace:session_create(test_session, Tracer, []),\n\
             1 = trace:process(Session, self(), true, [call]),\n\
             1 = trace:function(Session, {kernel_trace_session_smoke, run, 0}, true, []),\n\
             true = trace:session_destroy(Session),\n\
             ok.\n",
    );
    let outcome = drive_smoke(&dir, "kernel_trace_session_smoke", &[kernel_ebin()], 3000);
    assert_ok(outcome, "kernel:trace session API");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Part A: pure-Erlang container modules -- deep differential vs C BEAM
// ---------------------------------------------------------------------------

/// Shared exercise body for the container deep-differential. Both the OTP
/// oracle (run via `escript`) and the DREAM smoke module embed THIS EXACT
/// logic, so the only variable is the VM. It walks the edge-heavy surface of
/// `array`, `sets` (v1 + v2), `dict`, `orddict`, `gb_trees`, `gb_sets`,
/// `queue`, and `proplists` -- including the badarg paths (`gb_trees:insert`
/// on an existing key, `delete` vs `delete_any`, fixed-array out-of-range,
/// `dict:fetch` on a missing key, `queue:split` past the end) captured with
/// `catch` so the *exact* error tuple shape participates in the ETF.
///
/// `payload/0` returns `term_to_binary(Result)` where `Result` is a nested
/// list of `{Label, Value}` pairs. Byte-equality of the two ETF blobs proves
/// DREAM's interpreter -- and the term / list / map BIFs these pure-Erlang
/// modules sit on -- reproduces C BEAM down to every field and every error
/// reason. Any single divergence flips the blob.
///
/// `catch` is used deliberately for the badarg paths; the stacktrace tail is
/// NOT part of the captured value (we capture `{'EXIT', {Reason, _Stack}}`
/// via `err_reason/1`, which strips the trace) so the harness-specific call
/// stack does not leak into the oracle.
const CONTAINERS_BODY: &str = "\
    err_reason(F) ->\n\
        try F() of V -> {ok, V}\n\
        catch C:R -> {err, C, R} end.\n\
    \n\
    array_part() ->\n\
        A0 = array:new(),\n\
        A1 = array:set(5, x, A0),\n\
        S0 = array:set(4, v4, array:set(1, v1, array:new())),\n\
        SD = array:set(2, special, array:new(5, {default, special})),\n\
        Big = lists:foldl(fun(I,A)->array:set(I, I*I, A) end, array:new(), lists:seq(0,99)),\n\
        Sparse = array:set(1000, top, array:set(10, ten, array:new())),\n\
        [{new0_size, array:size(A0)},\n\
         {new0_fixed, array:is_fix(A0)},\n\
         {new_n10_fixed, array:is_fix(array:new(10))},\n\
         {new_default, array:default(array:new(10, {default,foo}))},\n\
         {opts_size, array:size(array:new([{size,5},{default,0}]))},\n\
         {get_unset, array:get(0, A0)},\n\
         {set_ext_size, array:size(A1)},\n\
         {get_after_set, array:get(5, A1)},\n\
         {get_gap, array:get(3, A1)},\n\
         {fixed_set_oob, err_reason(fun() -> array:set(10, x, array:new(3)) end)},\n\
         {fixed_get_oob, err_reason(fun() -> array:get(10, array:new(3)) end)},\n\
         {get_neg, err_reason(fun() -> array:get(-1, A0) end)},\n\
         {bad_index_atom, err_reason(fun() -> array:get(foo, array:new(3)) end)},\n\
         {bad_opt, err_reason(fun() -> array:new([{bad,opt}]) end)},\n\
         {resize_neg, err_reason(fun() -> array:resize(-1, array:new()) end)},\n\
         {resize_size, array:size(array:resize(8, A1))},\n\
         {from_list, array:to_list(array:from_list([a,b,c]))},\n\
         {to_orddict, array:to_orddict(array:from_list([a,b,c]))},\n\
         {from_list_default, array:default(array:from_list([a,b,c], default0))},\n\
         {sparse_to_list, array:sparse_to_list(S0)},\n\
         {to_list_full, array:to_list(S0)},\n\
         {sparse_size, array:sparse_size(S0)},\n\
         {sparse_foldl, array:sparse_foldl(fun(I,V,Acc)->[{I,V}|Acc] end, [], S0)},\n\
         {sparse_foldr, array:sparse_foldr(fun(I,V,Acc)->[{I,V}|Acc] end, [], S0)},\n\
         {foldl_full, array:foldl(fun(I,V,Acc)->[{I,V}|Acc] end, [], S0)},\n\
         {map, array:to_list(array:map(fun(_I,V)->V*10 end, array:from_list([1,2,3])))},\n\
         {foldr, array:foldr(fun(I,V,Acc)->[{I,V}|Acc] end, [], array:from_list([1,2,3]))},\n\
         {sparse_skips_explicit_default, array:sparse_to_list(SD)},\n\
         {relax_fixed, array:is_fix(array:relax(array:new(3)))},\n\
         {is_array_true, array:is_array(array:new())},\n\
         {is_array_false, array:is_array([1,2,3])},\n\
         {is_array_tuple, array:is_array({a,b})},\n\
         {reset_to_default, array:get(0, array:reset(0, array:from_list([10,20,30])))},\n\
         {reset_sparse, array:sparse_to_list(array:reset(0, array:from_list([10,20,30])))},\n\
         {big_get_99, array:get(99, Big)},\n\
         {big_get_100, array:get(100, Big)},\n\
         {sparse_big, array:sparse_to_list(Sparse)},\n\
         {sparse_big_size, array:size(Sparse)},\n\
         {sparse_big_count, array:sparse_foldl(fun(_,_,N)->N+1 end, 0, Sparse)}].\n\
    \n\
    sets_part() ->\n\
        A = sets:from_list([1,2,3,4]),\n\
        B = sets:from_list([3,4,5,6]),\n\
        SS = sets:from_list(lists:seq(1,100) ++ lists:seq(50,150)),\n\
        [{new_is_map, is_map(sets:new())},\n\
         {new_is_set, sets:is_set(sets:new())},\n\
         {v2_is_map, is_map(sets:new([{version,2}]))},\n\
         {v1_is_map, is_map(sets:new([{version,1}]))},\n\
         {size_add, sets:size(sets:add_element(a, sets:add_element(b, sets:add_element(a, sets:new()))))},\n\
         {del_then_member, sets:is_element(a, sets:del_element(a, sets:from_list([a,b])))},\n\
         {del_missing_size, sets:size(sets:del_element(zzz, sets:from_list([a,b])))},\n\
         {to_list_sorted, lists:sort(sets:to_list(sets:from_list([3,1,2,1,3])))},\n\
         {union, lists:sort(sets:to_list(sets:union(A,B)))},\n\
         {intersection, lists:sort(sets:to_list(sets:intersection(A,B)))},\n\
         {subtract, lists:sort(sets:to_list(sets:subtract(A,B)))},\n\
         {is_subset_t, sets:is_subset(sets:from_list([1,2]), A)},\n\
         {is_subset_f, sets:is_subset(B, A)},\n\
         {is_disjoint_t, sets:is_disjoint(sets:from_list([9,10]), A)},\n\
         {is_disjoint_f, sets:is_disjoint(B, A)},\n\
         {union_list, lists:sort(sets:to_list(sets:union([A,B,sets:from_list([7])])))},\n\
         {fold_sum, sets:fold(fun(E,Acc)->E+Acc end, 0, A)},\n\
         {filter, lists:sort(sets:to_list(sets:filter(fun(E)->E rem 2 =:= 0 end, A)))},\n\
         {map27, lists:sort(sets:to_list(sets:map(fun(E)->E*2 end, A)))},\n\
         {filtermap27, lists:sort(sets:to_list(sets:filtermap(fun(E)-> case E rem 2 of 0 -> {true,E*100}; _ -> false end end, A)))},\n\
         {v1_to_list_sorted, lists:sort(sets:to_list(sets:from_list([5,3,1], [{version,1}])))},\n\
         {v1_union_v2, lists:sort(sets:to_list(sets:union(sets:from_list([5,3,1], [{version,1}]), sets:from_list([1,2]))))},\n\
         {is_set_list, sets:is_set([1,2,3])},\n\
         {card, sets:size(SS)}].\n\
    \n\
    dict_part(M) ->\n\
        D1 = M:store(b, 2, M:store(a, 1, M:new())),\n\
        DM = M:from_list([{x,1},{y,2},{z,3}]),\n\
        D7 = M:append(lst, 2, M:append(lst, 1, D1)),\n\
        DT = M:from_list([{{k,I}, I} || I <- lists:seq(1,30)]),\n\
        [{empty_size, M:size(M:new())},\n\
         {size, M:size(D1)},\n\
         {fetch, M:fetch(a, D1)},\n\
         {find_ok, M:find(a, D1)},\n\
         {find_err, M:find(zzz, D1)},\n\
         {fetch_missing, err_reason(fun() -> M:fetch(zzz, D1) end)},\n\
         {is_key_t, M:is_key(a, D1)},\n\
         {is_key_f, M:is_key(z, D1)},\n\
         {store_overwrite, M:fetch(a, M:store(a, 100, D1))},\n\
         {erase, lists:sort(M:to_list(M:erase(a, D1)))},\n\
         {erase_missing, lists:sort(M:to_list(M:erase(zzz, D1)))},\n\
         {update, M:fetch(a, M:update(a, fun(V) -> V + 10 end, D1))},\n\
         {update_missing, err_reason(fun() -> M:update(zzz, fun(V)->V end, D1) end)},\n\
         {update_default, M:fetch(zzz, M:update(zzz, fun(V) -> V + 1 end, 99, D1))},\n\
         {update_default_exist, M:fetch(a, M:update(a, fun(V) -> V + 1 end, 99, D1))},\n\
         {update_counter, M:fetch(cnt, M:update_counter(cnt, 5, M:update_counter(cnt, 3, D1)))},\n\
         {append, M:fetch(lst, D7)},\n\
         {append_list, M:fetch(lst, M:append_list(lst, [3,4], D7))},\n\
         {append_list_new, M:fetch(new, M:append_list(new, [a,b], D1))},\n\
         {fold, lists:sort(M:fold(fun(K,V,Acc)->[{K,V}|Acc] end, [], DM))},\n\
         {map, lists:sort(M:to_list(M:map(fun(_K,V)->V*10 end, DM)))},\n\
         {filter, lists:sort(M:to_list(M:filter(fun(_K,V)->V>1 end, DM)))},\n\
         {from_list_dup, M:fetch(k, M:from_list([{k,1},{k,2},{k,3}]))},\n\
         {merge, lists:sort(M:to_list(M:merge(fun(_K,V1,V2)->V1+V2 end, M:from_list([{a,1},{b,2}]), M:from_list([{b,20},{c,30}]))))},\n\
         {fetch_keys, lists:sort(M:fetch_keys(DM))},\n\
         {tuple_key, M:fetch({k,15}, DT)},\n\
         {tuple_size, M:size(DT)},\n\
         {merge_collide, M:fetch({k,15}, M:merge(fun(_,V1,V2)->V1+V2 end, DT, M:from_list([{{k,15}, 1000}])))}].\n\
    \n\
    gbt_part() ->\n\
        T0 = gb_trees:empty(),\n\
        T1 = gb_trees:insert(2, b, gb_trees:insert(1, a, T0)),\n\
        Big = gb_trees:from_orddict([{K,K*10} || K <- [1,2,3,4,5]]),\n\
        Wide = gb_trees:from_orddict([{I, I} || I <- lists:seq(1,50)]),\n\
        MK = gb_trees:from_orddict(lists:sort([{3.0,a},{1,b},{atom,c},{<<\"bin\">>,d},{[1],e},{{t},f}])),\n\
        {SK,SV,_} = gb_trees:take_smallest(Big),\n\
        {LK,LV,_} = gb_trees:take_largest(Big),\n\
        [{empty_size, gb_trees:size(T0)},\n\
         {is_empty, gb_trees:is_empty(T0)},\n\
         {size, gb_trees:size(T1)},\n\
         {lookup_ok, gb_trees:lookup(1, T1)},\n\
         {lookup_none, gb_trees:lookup(99, T1)},\n\
         {get, gb_trees:get(2, T1)},\n\
         {get_missing, err_reason(fun() -> gb_trees:get(99, T1) end)},\n\
         {is_defined_t, gb_trees:is_defined(1, T1)},\n\
         {insert_dup, err_reason(fun() -> gb_trees:insert(1, z, T1) end)},\n\
         {enter_upsert, gb_trees:get(1, gb_trees:enter(1, updated, T1))},\n\
         {enter_new, gb_trees:get(5, gb_trees:enter(5, e, T1))},\n\
         {update, gb_trees:get(1, gb_trees:update(1, upd, T1))},\n\
         {update_missing, err_reason(fun() -> gb_trees:update(99, x, T1) end)},\n\
         {from_orddict, gb_trees:to_list(Big)},\n\
         {delete, gb_trees:to_list(gb_trees:delete(3, Big))},\n\
         {delete_missing, err_reason(fun() -> gb_trees:delete(99, Big) end)},\n\
         {delete_any_missing, gb_trees:to_list(gb_trees:delete_any(99, Big))},\n\
         {smallest, gb_trees:smallest(Big)},\n\
         {largest, gb_trees:largest(Big)},\n\
         {take_smallest, {SK,SV}},\n\
         {take_largest, {LK,LV}},\n\
         {take_missing, err_reason(fun() -> gb_trees:take(99, Big) end)},\n\
         {take_any_missing, gb_trees:take_any(99, Big)},\n\
         {keys, gb_trees:keys(Big)},\n\
         {values, gb_trees:values(Big)},\n\
         {balance, gb_trees:to_list(gb_trees:balance(Big))},\n\
         {map, gb_trees:to_list(gb_trees:map(fun(K,V)->K+V end, Big))},\n\
         {iter, gbt_iter(gb_trees:iterator(Big), [])},\n\
         {iter_from, gbt_iter(gb_trees:iterator_from(3, Big), [])},\n\
         {smallest_empty, err_reason(fun() -> gb_trees:smallest(T0) end)},\n\
         {balance_eq, gb_trees:to_list(Wide) =:= gb_trees:to_list(gb_trees:balance(Wide))},\n\
         {mixed_keys, gb_trees:keys(MK)}].\n\
    \n\
    gbs_part() ->\n\
        G1 = gb_sets:from_list([3,1,2,1,3]),\n\
        GMixed = gb_sets:from_list([3, 1.0, atom, <<\"b\">>, [x], {t}, 2]),\n\
        {TS,_} = gb_sets:take_smallest(G1),\n\
        [{empty_size, gb_sets:size(gb_sets:empty())},\n\
         {from_list, gb_sets:to_list(G1)},\n\
         {size, gb_sets:size(G1)},\n\
         {is_member_t, gb_sets:is_member(2, G1)},\n\
         {is_member_f, gb_sets:is_member(9, G1)},\n\
         {insert_dup, err_reason(fun() -> gb_sets:insert(2, G1) end)},\n\
         {add_dup, gb_sets:to_list(gb_sets:add(2, G1))},\n\
         {add_element, gb_sets:to_list(gb_sets:add_element(9, G1))},\n\
         {delete_missing, err_reason(fun() -> gb_sets:delete(99, G1) end)},\n\
         {delete_any_missing, gb_sets:to_list(gb_sets:delete_any(99, G1))},\n\
         {delete, gb_sets:to_list(gb_sets:delete(2, G1))},\n\
         {smallest, gb_sets:smallest(G1)},\n\
         {largest, gb_sets:largest(G1)},\n\
         {take_smallest, TS},\n\
         {smallest_empty, err_reason(fun() -> gb_sets:smallest(gb_sets:empty()) end)},\n\
         {union, gb_sets:to_list(gb_sets:union(G1, gb_sets:from_list([3,4,5])))},\n\
         {intersection, gb_sets:to_list(gb_sets:intersection(G1, gb_sets:from_list([2,3,9])))},\n\
         {subtract, gb_sets:to_list(gb_sets:subtract(G1, gb_sets:from_list([2])))},\n\
         {is_subset_t, gb_sets:is_subset(gb_sets:from_list([1,2]), G1)},\n\
         {is_disjoint_t, gb_sets:is_disjoint(gb_sets:from_list([7,8]), G1)},\n\
         {filter, gb_sets:to_list(gb_sets:filter(fun(E)->E>1 end, G1))},\n\
         {fold, gb_sets:fold(fun(E,A)->E+A end, 0, G1)},\n\
         {iter, gbs_iter(gb_sets:iterator(G1), [])},\n\
         {iter_from, gbs_iter(gb_sets:iterator_from(2, G1), [])},\n\
         {mixed_order, gb_sets:to_list(GMixed)},\n\
         {iter_mixed, gbs_iter(gb_sets:iterator(GMixed), [])}].\n\
    \n\
    queue_part() ->\n\
        Q0 = queue:new(),\n\
        Q1 = queue:in(3, queue:in(2, queue:in(1, Q0))),\n\
        QL = queue:from_list([a,b,c,d,e]),\n\
        {O1, Q2} = queue:out(Q1),\n\
        {O2, Q3} = queue:out_r(Q1),\n\
        {SA, SB} = queue:split(2, QL),\n\
        Q5 = lists:foldl(fun(X,Q)->queue:in(X,Q) end, queue:new(), lists:seq(1,20)),\n\
        SplitMatch = lists:all(fun(N) ->\n\
            {A,B} = queue:split(N, Q5),\n\
            {LA,LB} = lists:split(N, lists:seq(1,20)),\n\
            queue:to_list(A) =:= LA andalso queue:to_list(B) =:= LB\n\
          end, lists:seq(0,20)),\n\
        [{is_empty, queue:is_empty(Q0)},\n\
         {is_queue_no, queue:is_queue([1,2])},\n\
         {to_list, queue:to_list(Q1)},\n\
         {len, queue:len(Q1)},\n\
         {peek, queue:peek(Q1)},\n\
         {peek_r, queue:peek_r(Q1)},\n\
         {get, queue:get(Q1)},\n\
         {get_r, queue:get_r(Q1)},\n\
         {out, O1},\n\
         {out_rest, queue:to_list(Q2)},\n\
         {out_r, O2},\n\
         {out_r_rest, queue:to_list(Q3)},\n\
         {out_empty, element(1, queue:out(Q0))},\n\
         {peek_empty, queue:peek(Q0)},\n\
         {in_r, queue:to_list(queue:in_r(0, Q1))},\n\
         {reverse, queue:to_list(queue:reverse(QL))},\n\
         {head, queue:head(QL)},\n\
         {tail, queue:to_list(queue:tail(QL))},\n\
         {daeh, queue:daeh(QL)},\n\
         {liat, queue:to_list(queue:liat(QL))},\n\
         {head_empty, err_reason(fun() -> queue:head(Q0) end)},\n\
         {split_a, queue:to_list(SA)},\n\
         {split_b, queue:to_list(SB)},\n\
         {split0_a, queue:to_list(element(1, queue:split(0, QL)))},\n\
         {split_all_b, queue:to_list(element(2, queue:split(5, QL)))},\n\
         {split_oob, err_reason(fun() -> queue:split(99, QL) end)},\n\
         {join, queue:to_list(queue:join(queue:from_list([1,2]), queue:from_list([3,4])))},\n\
         {join_empty_l, queue:to_list(queue:join(Q0, QL))},\n\
         {filter, queue:to_list(queue:filter(fun(X)->X rem 2 =:= 0 end, queue:from_list([1,2,3,4,5,6])))},\n\
         {filter_expand, queue:to_list(queue:filter(fun(X)->[X,X] end, queue:from_list([1,2])))},\n\
         {filtermap, queue:to_list(queue:filtermap(fun(X)-> case X rem 2 of 0 -> {true, X*10}; _ -> false end end, queue:from_list([1,2,3,4])))},\n\
         {member_t, queue:member(c, QL)},\n\
         {member_f, queue:member(z, QL)},\n\
         {all, queue:all(fun(X)->X>0 end, queue:from_list([1,2,3]))},\n\
         {any, queue:any(fun(X)->X>2 end, queue:from_list([1,2,3]))},\n\
         {delete, queue:to_list(queue:delete(c, QL))},\n\
         {delete_r, queue:to_list(queue:delete_r(c, QL))},\n\
         {fold, queue:fold(fun(X,A)->X+A end, 0, queue:from_list([1,2,3,4]))},\n\
         {split_match, SplitMatch},\n\
         {join3, queue:to_list(queue:join(queue:join(queue:from_list([1,2]),queue:from_list([3])),queue:from_list([4,5])))}].\n\
    \n\
    proplists_part() ->\n\
        PL = [{a,1},{b,2},a,{c,3},{a,99},b,{d,[x]}],\n\
        [{get_value, proplists:get_value(a, PL)},\n\
         {get_value_atom, proplists:get_value(a, [a,{b,2}])},\n\
         {get_value_missing, proplists:get_value(zzz, PL)},\n\
         {get_value_default, proplists:get_value(zzz, PL, dflt)},\n\
         {get_value_first_wins, proplists:get_value(a, [{a,1},{a,2}])},\n\
         {get_all_values, proplists:get_all_values(a, PL)},\n\
         {lookup, proplists:lookup(a, PL)},\n\
         {lookup_atom, proplists:lookup(b, PL)},\n\
         {lookup_missing, proplists:lookup(zzz, PL)},\n\
         {lookup_all, proplists:lookup_all(a, PL)},\n\
         {is_defined_t, proplists:is_defined(a, PL)},\n\
         {is_defined_atom, proplists:is_defined(b, PL)},\n\
         {is_defined_f, proplists:is_defined(zzz, PL)},\n\
         {delete, proplists:delete(a, PL)},\n\
         {get_bool_atom, proplists:get_bool(b, [a,b,c])},\n\
         {get_bool_true, proplists:get_bool(x, [{x,true}])},\n\
         {get_bool_false, proplists:get_bool(x, [{x,false}])},\n\
         {get_bool_nonbool, proplists:get_bool(x, [{x,5}])},\n\
         {get_bool_missing, proplists:get_bool(zzz, PL)},\n\
         {get_keys, lists:sort(proplists:get_keys(PL))},\n\
         {append_values, proplists:append_values(a, [{a,[1,2]},{a,[3]},{a,4}])},\n\
         {unfold, proplists:unfold([a,{b,2},{c,true}])},\n\
         {compact, proplists:compact([{a,true},{b,2},{c,true}])},\n\
         {normalize_alias, proplists:normalize([{foo,1},bar], [{aliases,[{foo,baz}]},{negations,[{no_bar,bar}]}])},\n\
         {substitute_aliases, proplists:substitute_aliases([{a,alpha},{b,beta}], PL)},\n\
         {subst_chain, proplists:substitute_aliases([{a,b},{b,c}], [{a,1},{b,2}])},\n\
         {substitute_negations, proplists:substitute_negations([{no_a,a}], [no_a,{b,2}])},\n\
         {expand, proplists:expand([{{enable,true},[{a,1},{b,2}]}], [enable,{c,3}])},\n\
         {expand_noexpand, proplists:expand([{{enable,true},[{a,1}]}], [{c,3}])},\n\
         {expand_multi, proplists:expand([{{v,1},[{x,a}]},{{v,2},[{x,b}]}], [{v,2},{y,9}])},\n\
         {split, proplists:split([{a,1},b,{c,3},{a,2},d], [a,c])},\n\
         {property_kv, proplists:property(foo, 1)},\n\
         {to_map, lists:sort(maps:to_list(proplists:to_map([{a,1},a,{b,2},{a,99}])))},\n\
         {from_map, lists:sort(proplists:from_map(#{a=>1, b=>2}))}].\n\
    \n\
    payload() ->\n\
        term_to_binary(\n\
          [{array, array_part()},\n\
           {sets, sets_part()},\n\
           {dict, dict_part(dict)},\n\
           {orddict, dict_part(orddict)},\n\
           {gb_trees, gbt_part()},\n\
           {gb_sets, gbs_part()},\n\
           {queue, queue_part()},\n\
           {proplists, proplists_part()}]).\n\
    \n\
    gbt_iter(It, Acc) ->\n\
        case gb_trees:next(It) of\n\
            {K, V, It2} -> gbt_iter(It2, [{K,V}|Acc]);\n\
            none -> lists:reverse(Acc)\n\
        end.\n\
    \n\
    gbs_iter(It, Acc) ->\n\
        case gb_sets:next(It) of\n\
            {E, It2} -> gbs_iter(It2, [E|Acc]);\n\
            none -> lists:reverse(Acc)\n\
        end.\n";

/// Drive the OTP oracle for the container body: run it under `escript`, write
/// the raw ETF to a file, and return those bytes.
fn containers_oracle_etf(escript: &Path, dir: &Path) -> Vec<u8> {
    let etf_path = dir.join("containers_oracle.etf");
    let src = format!(
        "-module(containers_oracle).\n\
         -export([main/1]).\n\
         main([Out]) -> ok = file:write_file(Out, payload()).\n\
         {CONTAINERS_BODY}"
    );
    let erl = dir.join("containers_oracle.erl");
    std::fs::write(&erl, src).expect("write oracle .erl");
    let out = Command::new(escript)
        .arg(&erl)
        .arg(&etf_path)
        .output()
        .expect("spawn escript oracle");
    assert!(
        out.status.success(),
        "escript container oracle failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(&etf_path).expect("read container oracle ETF")
}

/// Deep differential for the pure-Erlang container modules: run the edge-heavy
/// `array` / `sets` / `dict` / `orddict` / `gb_trees` / `gb_sets` / `queue` /
/// `proplists` exercise through DREAM's interpreter and assert the
/// `term_to_binary` of the full result -- values *and* error-tuple shapes -- is
/// byte-identical to OTP 29.0.5's. These modules are pure Erlang sitting on the
/// term / list / map BIFs, so any divergence is a VM (or BIF) bug, not a
/// wrapper gap.
///
/// This probe found NO divergence: DREAM reproduces OTP exactly across the full
/// edge surface, including the badarg paths (`gb_trees:insert` on an existing
/// key, `delete` vs `delete_any`, fixed-array out-of-range, `dict:fetch` on a
/// missing key, `queue:split` past the end) and the subtle `array` sparse /
/// default semantics. It guards against a future regression in the term BIFs
/// these modules lean on.
#[test]
fn containers_deep_differential() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let Some(escript) = escript_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 escript not installed");
        return;
    };
    let dir = unique_tmpdir("containers-diff");

    // OTP oracle ETF.
    let oracle = containers_oracle_etf(&escript, &dir);
    assert!(!oracle.is_empty(), "oracle ETF must be non-empty");

    // DREAM: same body, but run/0 RETURNS the binary so the harness can read it.
    let src = format!(
        "-module(containers_diff).\n\
         -export([run/0]).\n\
         run() -> payload().\n\
         {CONTAINERS_BODY}"
    );
    let erl = dir.join("containers_diff.erl");
    std::fs::write(&erl, &src).expect("write dream .erl");
    let out = Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&erl)
        .output()
        .expect("spawn erlc");
    assert!(
        out.status.success(),
        "erlc failed for containers_diff:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let outcome = drive_smoke(&dir, "containers_diff", &[kernel_ebin()], 200_000);
    let dream = expect_binary(outcome, "containers_deep_differential");

    assert_eq!(
        dream,
        oracle,
        "container ETF diverged: DREAM produced different results / error shapes \
         than C BEAM across array/sets/dict/orddict/gb_trees/gb_sets/queue/proplists. \
         DREAM={} bytes, OTP={} bytes.",
        dream.len(),
        oracle.len()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
