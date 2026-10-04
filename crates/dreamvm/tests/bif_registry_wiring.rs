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

#[cfg(unix)]
#[test]
fn prim_file_device_cwd_nif_is_local_stub_only() {
    let t = table();
    let module = erly_symbols::Atom::from_utf8(b"prim_file").expect("valid atom");
    let function = erly_symbols::Atom::from_utf8(b"get_device_cwd_nif").expect("valid atom");

    assert_eq!(t.lookup("prim_file", "get_device_cwd_nif", 1), None);
    assert_eq!(t.resolve_bif(&module, &function, 1), None);
    assert_eq!(t.resolve_static_bif(&module, &function, 1), None);
    let private = t
        .resolve_nif_intercept(&module, &function, 1)
        .expect("loaded prim_file NIF stub must bind");
    assert_eq!(
        t.entry_view(private).expect("private dense row").visibility,
        dreamvm_bif_traits::BifVisibility::PrivateNif
    );
}

#[test]
fn crypto_streaming_nifs_are_local_stub_only() {
    let t = table();

    for (public, private, arity) in [
        ("hash_init", "hash_init_nif", 1),
        ("hash_update", "hash_update_nif", 2),
        ("hash_final", "hash_final_nif", 1),
        ("hash_final_xof", "hash_final_xof_nif", 2),
    ] {
        let module = erly_symbols::Atom::from_utf8(b"crypto").expect("valid atom");
        let public = erly_symbols::Atom::from_utf8(public.as_bytes()).expect("valid atom");
        let private = erly_symbols::Atom::from_utf8(private.as_bytes()).expect("valid atom");

        assert_eq!(t.lookup("crypto", public.as_str(), arity), None);
        assert_eq!(t.resolve_bif(&module, &public, arity), None);
        assert_eq!(t.resolve_static_bif(&module, &public, arity), None);

        assert_eq!(t.lookup("crypto", private.as_str(), arity), None);
        assert_eq!(t.resolve_bif(&module, &private, arity), None);
        assert_eq!(t.resolve_static_bif(&module, &private, arity), None);
        let intercepted = t
            .resolve_nif_intercept(&module, &private, arity)
            .unwrap_or_else(|| panic!("crypto:{} private NIF stub must bind", private.as_str()));
        assert_eq!(
            t.entry_view(intercepted)
                .expect("private crypto dense row")
                .visibility,
            dreamvm_bif_traits::BifVisibility::PrivateNif,
        );
    }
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
    // Public lexical BIFs and private module-local NIF stubs use their
    // respective canonical resolver indexes.
    let t = table();
    for entry in dreamvm_bif_erlang::SELECTED_PROCESS_BIF_REGISTRY.iter() {
        match entry.visibility {
            dreamvm_bif_traits::BifVisibility::Public => {
                assert_resolves(&t, entry.module, entry.function, entry.arity);
            }
            dreamvm_bif_traits::BifVisibility::PrivateNif => {
                let module = erly_symbols::Atom::from_utf8(entry.module.as_bytes())
                    .expect("valid registration module");
                let function = erly_symbols::Atom::from_utf8(entry.function.as_bytes())
                    .expect("valid registration function");
                assert_eq!(t.resolve_bif(&module, &function, entry.arity), None);
                assert!(
                    t.resolve_nif_intercept(&module, &function, entry.arity)
                        .is_some(),
                    "{}:{}/{} private NIF stub must bind",
                    entry.module,
                    entry.function,
                    entry.arity,
                );
            }
        }
    }
}

#[test]
fn erlang_garbage_collect_1_remains_an_erlang_function() {
    let t = table();
    assert!(
        t.resolve_bif(
            &erly_symbols::Atom::from_utf8(b"erlang").expect("valid atom"),
            &erly_symbols::Atom::from_utf8(b"garbage_collect").expect("valid atom"),
            1,
        )
        .is_none(),
        "OTP implements erlang:garbage_collect/1 in erlang.erl"
    );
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
