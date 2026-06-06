//! Pin the BIF MFAs the v0.5 Phase 3 iters 13-16 wired up.
//!
//! The phase3 boot probe (`phase3_otp_boot.rs`) is the integration
//! verifier but is `#[ignore]`-d because it fails by design until kernel
//! boots. The crate-local unit tests in `dreamvm-bif-erlang::bitwise`,
//! `dreamvm-bif-file::ops`, etc. cover the BIF BODIES (math correctness,
//! reply shape, etc.). What neither covers is the registry WIRING -- "the
//! BIF table built by `dreamvm::build_bif_table()` actually contains
//! these MFAs at the expected arities."
//!
//! This test pins that wiring. A regression where a BIF body's
//! registration is accidentally removed from a `BIF_REGISTRY` slice (e.g.
//! during a refactor) would slip past every other test today; it would
//! re-surface only when the phase3 probe is manually run.
//!
//! Add new MFAs as future iters land a BIF; remove an MFA only if the
//! BIF itself is intentionally retired.

use dreamvm_bif_erlang::BifTable;
use dreamvm_term::BifResolver;

fn table() -> BifTable {
    dreamvm::build_bif_table()
}

fn assert_resolves(table: &BifTable, module: &str, function: &str, arity: u32) {
    assert!(
        table
            .resolve_bif(
                &erly_symbols::Atom::from_utf8(module.as_bytes()).expect("valid atom"),
                &erly_symbols::Atom::from_utf8(function.as_bytes()).expect("valid atom"),
                arity,
            )
            .is_some(),
        "{module}:{function}/{arity} must be registered in the canonical BIF table"
    );
}

#[test]
fn iter_14_bitwise_bifs_are_registered() {
    let t = table();
    for (m, f, a) in [
        ("erlang", "band", 2),
        ("erlang", "bor", 2),
        ("erlang", "bxor", 2),
        ("erlang", "bnot", 1),
        ("erlang", "bsl", 2),
        ("erlang", "bsr", 2),
    ] {
        assert_resolves(&t, m, f, a);
    }
}

#[test]
fn iter_15_file_native_name_encoding_bif_is_registered() {
    let t = table();
    assert_resolves(&t, "file", "native_name_encoding", 0);
}

#[test]
fn iter_16_prim_file_read_file_info_arities_are_registered() {
    let t = table();
    // /1 was there pre-iter-16; /2 was the iter-16 addition. Pin both
    // arities so a refactor that collapses one onto the other surfaces
    // the change here, not at boot time.
    assert_resolves(&t, "prim_file", "read_file_info", 1);
    assert_resolves(&t, "prim_file", "read_file_info", 2);
}

#[test]
fn iter_19_erlang_trunc_bif_is_registered() {
    // beam_lib.beam (autoloaded during kernel boot's code_server start)
    // emits a `bif1 erlang:trunc/1` call; without this entry the IR
    // lowerer raises "unknown BIF erlang:trunc/1" and beam_lib.beam fails
    // to lower, which then surfaces as autoload-then-undef during boot.
    let t = table();
    assert_resolves(&t, "erlang", "trunc", 1);
}

#[test]
fn iter_22_erlang_unary_minus_bif_is_registered() {
    // binary.beam (autoloaded after beam_lib loads during kernel boot)
    // emits a `bif1 erlang:-/1` (unary minus). DREAM had `erlang:-/2`
    // (binary subtract) registered pre-iter-22 but not the negation
    // arity; without /1 the IR lowerer raised "unknown BIF erlang:-/1".
    let t = table();
    assert_resolves(&t, "erlang", "-", 1);
}

#[test]
fn iter_23_erlang_round_bif_is_registered() {
    // gb_sets.beam (autoloaded after binary loads during kernel boot)
    // emits a `bif1 erlang:round/1`. Pre-iter-23 the IR lowerer raised
    // "unknown BIF erlang:round/1" and gb_sets.beam failed to lower.
    let t = table();
    assert_resolves(&t, "erlang", "round", 1);
}

#[test]
fn process_bifs_resolve_after_build_bif_table() {
    // BifTable::resolve_bif must return Some for every process-BIF MFA so
    // that IR lowering never fails with IrError::UnknownBif if a future OTP
    // version emits gc_bif*/bif1/bif2 for one of these. The canonical table
    // built by build_bif_table() calls extend_process_bifs() which registers
    // stub entries for each PROCESS_BIF_REGISTRY member.
    let t = table();
    for (m, f, a) in [
        ("erlang", "self", 0),
        ("erlang", "node", 0),
        ("erlang", "send", 2),
        ("erlang", "send", 3),
        ("erlang", "spawn", 3),
        ("erlang", "spawn_link", 3),
        ("erlang", "spawn_opt", 2),
        ("erlang", "spawn_opt", 4),
        ("erlang", "exit", 2),
        ("erlang", "monitor", 2),
        ("erlang", "monitor", 3),
        ("erlang", "demonitor", 1),
        ("erlang", "demonitor", 2),
        ("erlang", "link", 1),
        ("erlang", "unlink", 1),
        ("erlang", "process_flag", 2),
        ("erlang", "process_info", 2),
        ("erlang", "register", 2),
        ("erlang", "unregister", 1),
        ("erlang", "whereis", 1),
        ("erlang", "registered", 0),
        ("erlang", "is_process_alive", 1),
        ("erlang", "function_exported", 3),
        ("erlang", "group_leader", 0),
        ("erlang", "group_leader", 2),
        ("erlang", "garbage_collect", 0),
        ("erlang", "garbage_collect", 1),
        ("erlang", "ref_to_list", 1),
        ("erlang", "pid_to_list", 1),
        ("erlang", "port_to_list", 1),
    ] {
        assert_resolves(&t, m, f, a);
    }
}

#[test]
fn task_126_create_dist_channel_is_registered() {
    // erts_internal:create_dist_channel/3 must be wired so that
    // net_kernel can call it without hitting an undef at boot.
    let t = table();
    assert_resolves(&t, "erts_internal", "create_dist_channel", 3);
}

#[test]
fn otp27_coverage_bifs_resolve() {
    // OTP 27+ added six native coverage BIFs in bif.tab.  DREAM stubs them
    // via `#[bif]` entries in `dreamvm-bif-erlang` so that:
    //   (a) IR lowering resolves the MFAs when bytecode compiled against OTP
    //       27+ emits `bif0`/`gc_bif` opcodes for them.
    //   (b) The `bif0` fast path in the interpreter dispatches them correctly.
    // The `dispatch_code_bif` intercept in `dreamvm-interp` covers the
    // common `call_ext` path; this test pins the registry wiring.
    //
    // OTP source: erts/emulator/beam/bif.tab:792-797.
    let t = table();
    for (m, f, a) in [
        ("code", "coverage_support", 0),
        ("code", "get_coverage_mode", 0),
        ("code", "get_coverage_mode", 1),
        ("code", "get_coverage", 2),
        ("code", "reset_coverage", 1),
        ("code", "set_coverage_mode", 1),
    ] {
        assert_resolves(&t, m, f, a);
    }
}
