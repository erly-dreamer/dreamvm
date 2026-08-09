//! Tests for `BifTable`: lookup by MFA, entry retrieval, and dispatch.
//!
//! Coverage:
//! - `BifTable::lookup` returns the correct `BifRef` for each of the core BIFs.
//! - `BifTable::entry` resolves a `BifRef` to the correct `BifEntry`.
//! - `BifTable::dispatch` invokes the right BIF body.
//! - `BifTable::lookup` returns `None` for an unregistered MFA.
//! - All registry entries are reachable.

mod mock_interner;

use dreamvm_bif_erlang::{BIF_REGISTRY, BifTable};
use dreamvm_error::{BifCostMetadata, BifRegistration, Class, NativeOutcome};
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

// ---------------------------------------------------------------------------
// Lookup tests
// ---------------------------------------------------------------------------

#[test]
fn lookup_core_bifs_returns_some() {
    let table = BifTable::new();
    let expected_mfas: &[(&str, &str, u32)] = &[
        ("erlang", "+", 2),
        ("erlang", "-", 2),
        ("erlang", "*", 2),
        ("erlang", "div", 2),
        ("erlang", "rem", 2),
        ("erlang", "==", 2),
        ("erlang", "=:=", 2),
        ("erlang", "<", 2),
        ("erlang", ">", 2),
        ("erlang", "=<", 2),
        ("erlang", ">=", 2),
        ("erlang", "/=", 2),
        ("erlang", "=/=", 2),
        ("erlang", "is_integer", 1),
        ("erlang", "is_atom", 1),
        ("erlang", "error", 1),
        ("erlang", "throw", 1),
        ("erlang", "exit", 1),
    ];
    for (module, function, arity) in expected_mfas {
        assert!(
            table.lookup(module, function, *arity).is_some(),
            "expected BIF {module}:{function}/{arity} in table"
        );
    }
}

#[test]
fn lookup_returns_none_for_unregistered_mfa() {
    let table = BifTable::new();
    assert!(table.lookup("erlang", "not_a_bif", 0).is_none());
    assert!(table.lookup("lists", "+", 2).is_none());
    // `erlang:+/1` (unary plus) IS registered post-Phase-5 iter 2; pick
    // a still-unregistered arity for the wrong-arity check.
    assert!(table.lookup("erlang", "+", 3).is_none()); // wrong arity
}

#[test]
fn lookup_add_returns_consistent_bif_ref() {
    let table = BifTable::new();
    let ref1 = table.lookup("erlang", "+", 2).unwrap();
    let ref2 = table.lookup("erlang", "+", 2).unwrap();
    assert_eq!(
        ref1, ref2,
        "repeated lookup of same MFA must return same BifRef"
    );
}

#[test]
fn wrapper_requirement_is_attached_to_registered_bif_refs() {
    fn answer(_args: &[Term]) -> NativeOutcome {
        NativeOutcome::Return(Term::int(42))
    }

    let mut table = BifTable::new();
    table.extend_entries([
        BifRegistration::manual(
            "wrapper",
            "answer",
            0,
            1,
            answer as dreamvm_error::BifFn,
            BifCostMetadata::legacy(),
            env!("CARGO_PKG_NAME"),
            module_path!(),
        ),
        BifRegistration::manual(
            "native_only",
            "answer",
            0,
            1,
            answer as dreamvm_error::BifFn,
            BifCostMetadata::legacy(),
            env!("CARGO_PKG_NAME"),
            module_path!(),
        ),
    ]);
    table.require_wrapper_module("wrapper");

    let wrapped = table.lookup("wrapper", "answer", 0).unwrap();
    let native_only = table.lookup("native_only", "answer", 0).unwrap();
    assert!(table.requires_wrapper(wrapped));
    assert!(!table.requires_wrapper(native_only));
}

// ---------------------------------------------------------------------------
// Entry retrieval tests
// ---------------------------------------------------------------------------

#[test]
fn entry_resolves_add_bif_ref() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "+", 2).unwrap();
    let entry = table.entry(bif_ref).unwrap();
    assert_eq!(entry.module, "erlang");
    assert_eq!(entry.function, "+");
    assert_eq!(entry.arity, 2);
    assert_eq!(entry.cost_model.constant(), Some(2));
}

#[test]
fn entry_resolves_is_integer_bif_ref() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "is_integer", 1).unwrap();
    let entry = table.entry(bif_ref).unwrap();
    assert_eq!(entry.module, "erlang");
    assert_eq!(entry.function, "is_integer");
    assert_eq!(entry.arity, 1);
    assert_eq!(entry.cost_model.constant(), Some(1));
}

#[test]
fn entry_for_out_of_range_bif_ref_returns_none() {
    use dreamvm_term::BifRef;
    let table = BifTable::new();
    let oob = BifRef::new(table.inventory_len() as u32 + 1);
    assert!(table.entry(oob).is_none());
}

// ---------------------------------------------------------------------------
// Dispatch tests
// ---------------------------------------------------------------------------

#[test]
fn dispatch_add_returns_correct_result() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "+", 2).unwrap();
    let result = match table.dispatch(bif_ref, &[int(3), int(4)]) {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::Trap(_) => unreachable!(
            "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
        ),
        NativeOutcome::Yielding(_) => unreachable!("arithmetic BIFs do not yield CPU work"),
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    assert_eq!(result, int(7));
}

#[test]
fn dispatch_sub_returns_correct_result() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "-", 2).unwrap();
    let result = match table.dispatch(bif_ref, &[int(10), int(3)]) {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::Trap(_) => unreachable!(
            "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
        ),
        NativeOutcome::Yielding(_) => unreachable!("arithmetic BIFs do not yield CPU work"),
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    assert_eq!(result, int(7));
}

#[test]
fn dispatch_error_raises_error_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "error", 1).unwrap();
    let err = table
        .dispatch(bif_ref, &[int(42)])
        .into_sync_result()
        .unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, int(42));
}

#[test]
fn dispatch_exit_raises_exit_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "exit", 1).unwrap();
    let err = table
        .dispatch(bif_ref, &[int(99)])
        .into_sync_result()
        .unwrap_err();
    assert_eq!(err.class, Class::Exit);
}

#[test]
fn dispatch_throw_raises_throw_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "throw", 1).unwrap();
    let err = table
        .dispatch(bif_ref, &[int(7)])
        .into_sync_result()
        .unwrap_err();
    assert_eq!(err.class, Class::Throw);
}

// ---------------------------------------------------------------------------
// Registry completeness
// ---------------------------------------------------------------------------

#[test]
fn registry_has_no_duplicate_mfas() {
    // No two entries may share the same (module, function, arity) triple.
    // A duplicate would mean one BIF silently shadows another in BifTable::new,
    // which panics in debug builds but is a silent bug in release.  This test
    // catches the root cause at the static registry level before the table is
    // even built.
    use std::collections::HashSet;
    let mut seen: HashSet<(&str, &str, u32)> = HashSet::new();
    for entry in BIF_REGISTRY.iter() {
        let key = (entry.module, entry.function, entry.arity);
        assert!(
            seen.insert(key),
            "duplicate MFA in BIF_REGISTRY: {}:{}/{}",
            entry.module,
            entry.function,
            entry.arity,
        );
    }
}

#[test]
fn registry_all_expected_modules_are_present() {
    // The registry must contain at least one entry from each expected module.
    // This catches accidental removal of a whole module's BIF set (e.g.
    // counters:* moving to another registry without a corresponding removal
    // of the `counters` module from the allowed set).
    let modules_present: std::collections::HashSet<&str> =
        BIF_REGISTRY.iter().map(|e| e.module).collect();
    for expected in &["erlang", "io", "counters"] {
        assert!(
            modules_present.contains(expected),
            "expected module '{}' has no entries in BIF_REGISTRY",
            expected,
        );
    }
}

#[test]
fn registry_all_entries_are_erlang_io_or_counters_module() {
    // The `erlang:*` BIFs, the `io:*` formatting BIFs, the `counters:*`
    // BIFs (v0.5 B4 -- counters is implemented natively rather than loaded as
    // preloaded bytecode; see `crate::counters`), the `os:*` time BIFs
    // (v0.5 Phase 3 iter 10 -- os:system_time/perf_counter; OTP's `os.erl`
    // declares these as NIF stubs so DREAM owns them at the BIF layer),
    // `unicode:*` chardata-flattening BIFs (v0.5 Phase 4 iter 48 --
    // `unicode.beam` wraps NIF stubs; DREAM owns the conversion),
    // `re:*` regex BIFs (v0.5 Phase 4 iter 52 -- `re.beam` cannot lower),
    // `prim_tty:*` terminal-detection BIFs (v0.5 Phase 4 iter 50 --
    // `prim_tty.beam` uses opcode `nif_start`), and the
    // `erts_internal:*` helpers (iter 48 -- the NIF helpers behind
    // `string:list_to_integer/1`),
    // `string:*` prefix-parse BIFs (`string:list_to_float/1` -- strtod-style
    // prefix parse; see `crate::stdlib::bif_string_list_to_float_1`), and
    // `records:*` native-record accessors (OTP 29 typed records; `records.erl`
    // declares them as NIF stubs, and `io_lib:write_record/4` needs three of
    // them to render `#Mod:Name{...}` at all -- see `crate::records_mod`).
    // logger:* and error_logger:* moved to the `dreamvm-logging` backend in
    // v0.5 B3 and are no longer registered here. See `crate::io_format`.
    for entry in BIF_REGISTRY.iter() {
        assert!(
            matches!(
                entry.module,
                "erlang"
                    | "io"
                    | "counters"
                    | "os"
                    | "unicode"
                    | "re"
                    | "prim_tty"
                    | "records"
                    | "erts_internal"
                    | "binary"
                    // ADR 0036: the capability-gated `dreamvm_test` veneer verbs
                    // appear in the full BIF_REGISTRY view (which indexes every
                    // inventory `#[bif]`); their absence on a production VM is
                    // enforced at the BifTable/VmRegistries capability layer, not
                    // by this metadata list.
                    | "dreamvm_test"
                    // EEP-54 formatter for typed DREAM-native conversion
                    // failures; generated stack metadata names this module.
                    | "dreamvm_native_errors"
                    // v0.5 Phase 5 iter 6: telemetry no-op intercepts (the
                    // handler chain is observably empty until DREAM consumes
                    // it; see `crate::telemetry`).
                    | "telemetry"
                    // v0.5 Phase 5 substrate: math:* native BIFs (math.erl
                    // ships as a NIF module in OTP; DREAM owns the surface).
                    | "math"
                    // DREAM provides the supported rand surface with a native
                    // Xoshiro256++ generator. See `crate::rand_mod` for the
                    // sequence-compatibility contract.
                    | "rand"
                    // v0.6 erts_internal sweep: `atomics:*` NIFs are
                    // implemented natively here (atomics.erl uses nif_error;
                    // DREAM owns the surface). See `crate::erts_internal`.
                    | "atomics"
                    // v0.6 zlib batch: `zlib:*` NIFs implemented natively via
                    // `flate2` (zlib.erl is a NIF stub module; DREAM owns the
                    // surface). See `crate::zlib_mod`.
                    | "zlib"
                    // v0.7 NIF-5: `zstd:compress`/`decompress` implemented
                    // natively via libzstd (zstd.erl is a NIF module; DREAM owns
                    // the surface). See `dreamvm-bif-zstd`.
                    | "zstd"
                    // `erts_debug:*` term-size calculators (flat_size/1,
                    // size/1); see `crate::erts_debug`.
                    | "erts_debug"
                    // v0.7 #272-273: `erl_debugger:*` process-debugger attach +
                    // breakpoint-install surface (OTP 28+). OTP's
                    // erl_debugger.erl bodies are nif_error stubs; DREAM owns the
                    // surface natively. See `crate::erl_debugger`.
                    | "erl_debugger"
                    // OTP 27+ native coverage BIFs (code:get_coverage/2,
                    // code:set_coverage_mode/1, code:reset_coverage/1); the
                    // OTP code.erl declares these as NIF stubs. See
                    // `crate::code_coverage`.
                    | "code"
                    // prim_buffer NIF surface (prim_buffer:new/0 etc.); OTP's
                    // prim_buffer.erl declares these as NIF stubs. See
                    // `crate::prim_buffer`.
                    | "prim_buffer"
                    // NIF-3: `dreamvm:*` first-party observability BIFs
                    // (`dreamvm:resource_info/0,1`). Not an OTP module -- a purely
                    // additive DREAM-native namespace. See `crate::dreamvm_mod`.
                    | "dreamvm"
                    // dreamvm-bif-file BIFs (prim_file:*, file:*, erl_prim_loader:*)
                    // and its transitive dependency dreamvm-bif-inet (gen_tcp:*,
                    // gen_udp:*, inet:*, prim_inet:*) are now linked into this crate
                    // via the dreamvm-bif-file dependency added for the B4 prim_file
                    // fd routing fix. inventory collects their BIF registrations
                    // across the whole linked binary.
                    | "prim_file"
                    | "file"
                    | "erl_prim_loader"
                    | "gen_tcp"
                    | "gen_udp"
                    // The classic SCTP module is hosted natively for the same
                    // reason as its siblings above: it reaches the network only
                    // through `prim_inet:open/3`, which DREAM stubs because it
                    // hosts no `inet_drv` port-driver protocol, and OTP gives
                    // `gen_sctp` no `inet_backend => socket` path to route it
                    // onto the modern host instead.
                    | "gen_sctp"
                    | "inet"
                    // v0.7 esock: the native prim_socket (socket:* host) and
                    // prim_net (net:* host) modules in dreamvm-bif-inet. OTP's
                    // prim_socket.erl / prim_net.erl are NIF modules; DREAM owns
                    // the surface. See `dreamvm-bif-inet::{socket_nif,net_nif}`.
                    | "prim_socket"
                    | "prim_net"
                    | "inet_udp"
                    | "prim_inet"
                    // inet_db:register_socket/2 -- native shadow for the
                    // socket-alternative `peer` accept path: OTP's clause guards
                    // `is_port(Socket)` but DREAM's accepted socket is a Resource
                    // Ref, so the `inet_db.beam` bytecode function_clauses. The
                    // shadow returns `true` (the registration is dead weight --
                    // nothing in DREAM calls `inet_db:lookup_socket` on these
                    // native-shadowed sockets). See
                    // `dreamvm-bif-inet::tcp::bif_inet_db_register_socket_2`.
                    | "inet_db"
                    | "string"
                    // v0.6 BEAM-triggered outbound connect: dreamvm_internal:connect_node/1
                    // is the DREAM-internal primitive the net_kernel surrogate
                    // (`dreamvm_net_kernel.erl`) routes `net_kernel:connect_node/1`
                    // through -- it enqueues the dial for the daemon serve loop and
                    // traps until it resolves. See `crate::lifecycle`.
                    | "dreamvm_internal"
            ),
            "unexpected module on entry {}:{}/{}",
            entry.module,
            entry.function,
            entry.arity,
        );
    }
}

#[test]
fn default_table_equals_new_table_lookup() {
    use dreamvm_bif_erlang::BifTable;
    let t1 = BifTable::new();
    let t2 = BifTable::default();
    // Both tables should resolve the same MFA to the same index.
    let r1 = t1.lookup("erlang", "+", 2).unwrap();
    let r2 = t2.lookup("erlang", "+", 2).unwrap();
    assert_eq!(r1, r2);
}
