//! Checks that DREAM can lower the OTP modules required during kernel and
//! standard-library boot. A failure names the module that no longer loads
//! instead of surfacing later as an `undef` in a longer boot sequence.
//!
//! The test skips when neither `DREAM_OTP_ROOT` nor `erl` on `PATH` identifies
//! an OTP installation. Run it directly with:
//!
//! ```sh
//! cargo test -p dreamvm --test phase3_otp_module_loadability -- --nocapture
//! ```

use dreamvm_atom_table::AtomTable;
use dreamvm_sched::Scheduler;
use dreamvm_test_toolchain::OtpInstallation;

/// Modules that MUST load cleanly for Phase 3's empirical boot loop to make
/// progress. Each entry is `(name, expected_outcome)` where `Ok` means
/// portable resolution and lowering succeeds; `KnownGap(reason)` is a
/// documented IR-lowering gap surfaced by the current loader (the loader is
/// expected to fail on these until the named opcode/feature lands).
///
/// When a `KnownGap` entry's reason changes, that is a signal: either the
/// gap closed (good -- flip to `Ok`) or a new gap appeared (bad -- update
/// the reason after investigation). The string match is intentionally
/// substring-based so loader error formatting tweaks do not break the test.
const BOOT_CRITICAL_MODULES: &[(&str, Expect)] = &[
    // The OTP behaviours and primitives the boot loop walks through.
    ("lists", Expect::Ok),
    ("maps", Expect::Ok),
    ("queue", Expect::Ok),
    ("gen_server", Expect::Ok),
    ("gen", Expect::Ok),
    ("proc_lib", Expect::Ok),
    ("supervisor", Expect::Ok),
    ("application", Expect::Ok),
    ("application_controller", Expect::Ok),
    ("kernel", Expect::Ok),
    ("logger", Expect::Ok),
    ("logger_server", Expect::Ok),
    ("logger_simple_h", Expect::Ok),
    ("logger_config", Expect::Ok),
    ("logger_backend", Expect::Ok),
    ("persistent_term", Expect::Ok),
    // iter 14: bitwise BIFs let `os.beam` lower (it uses `band/2`).
    // Regression here would surface as "iter 14 unwound."
    ("os", Expect::Ok),
    // iter 17a + 17b: `bs_init_writable` and `bs_get_binary2` land,
    // so `peer.beam` now lowers cleanly. The previous KnownGap reason
    // here was the diagnostic anchor for iter 17.
    ("peer", Expect::Ok),
    // `file.beam` lowers (uses no opcodes DREAM doesn't support); this
    // is the BEAM-side wrapper that delegates to `prim_file:*` NIFs.
    // Pin it as a load gate so the iter-15 file shim regression net
    // covers the autoload step.
    ("file", Expect::Ok),
    // `prim_file.beam` lowers cleanly now that `nif_start` is a no-op
    // marker. The marker is the BEAM-compiler hint that the function
    // body would be replaced by a registered NIF; DREAM does not load
    // NIFs and the prim_file functions are intercepted at the BIF
    // level, so the marker just falls through to the stub body which
    // raises `nif_error` -- never executed in practice. Pinned so a
    // future lowering regression on this surface fires loudly.
    // B1: prim_file's on_load (if present) is short-circuited because
    // DREAM's BIF table natively covers the full prim_file surface.
    ("prim_file", Expect::Ok),
    // `prim_buffer.beam` -- the preloaded ERTS binary buffer primitive.
    // OTP 29's prim_buffer.beam uses `-nifs([...])` markers without a
    // `-on_load` directive, so no on_load runner is spawned. DREAM's
    // `dreamvm-bif-erlang::prim_buffer` covers the full surface.
    // B1: prim_buffer's on_load (if present) is short-circuited by the
    // NATIVE_NIF_MODULES guard in run_on_load_for_module.
    ("prim_buffer", Expect::Ok),
    // iter 17b unblocked `erlang.beam` -- it used `bs_get_binary2`
    // (plus a handful of already-supported ops). Pin the loader green
    // here too; a future opcode regression in the erts erlang module
    // will fail the smoke loudly.
    ("erlang", Expect::Ok),
    // iters 24-26: the full UTF-{8,16,32} match family landed; `unicode.beam`
    // lowers cleanly through the kernel autoload sweep. Pinned green here so
    // a future opcode regression on any of the three surfaces fires loudly.
    ("unicode", Expect::Ok),
    // OTP 29.0.5: `rand.beam` uses opcode `bif3` (num 185); lowering landed
    // (see Instruction::Bif3 + op_bif3 in dreamvm-interp). Pinned green
    // here so a future opcode regression fires loudly.
    ("rand", Expect::Ok),
    // `xmerl.beam` -- rebar3 hex.pm manifest parsing. Pure Erlang module
    // using binary pattern matching. Backlog item: "xmerl auto-load
    // verification (rebar3 hex.pm manifest parsing). Pure Erlang but uses
    // binary pattern matching." Pinned here so any opcode regression on
    // the xmerl surface fires loudly.
    ("xmerl", Expect::Ok),
    // `error_logger.beam` -- proc_lib:crash_report calls
    // `error_logger:limit_term/1` (via `get_format_depth/0`) when a
    // supervised child crashes. The macro_log option-(a) spike (commit
    // `1c52e2f`, reverted) surfaced this as `undef` -- which would
    // indicate either an autoload-path issue or
    // `autoload_already_failed` cache poisoning. Pin loadability here
    // so a regression is caught loudly; the dispatch-time undef
    // (separately reproduced or not) is a different layer.
    ("error_logger", Expect::Ok),
    // `io_lib.beam` (stdlib) -- logger_formatter calls io_lib:scan_format/2
    // and io_lib:build_text/2 to format log events. These are pure Erlang
    // in io_lib.erl; they must autoload cleanly from the OTP code path.
    // Pinning here so a lowering regression in the stdlib IO surface fires
    // loudly before the Phoenix-boot formatter cascade.
    ("io_lib", Expect::Ok),
    // `io_lib_format.beam` (stdlib) -- io_lib:scan_format/2 delegates to
    // io_lib_format:scan/2; io_lib:build_text calls io_lib_format:build.
    // Pure Erlang; must load alongside io_lib.
    ("io_lib_format", Expect::Ok),
    // `logger_formatter.beam` (kernel) -- the default OTP log formatter.
    // Autoloaded when any log event hits the kernel logger handler.
    // Pinning here so lowering regressions in the formatter surface loudly.
    ("logger_formatter", Expect::Ok),
    // `logger_olp.beam` (kernel) -- the overload-protection gen_server used
    // by logger_std_h. Loads cleanly; BIF primitives verified by
    // crates/dreamvm-logging/tests/logger_olp_smoke.rs. Full gen_server
    // lifecycle test (start_link / load / mode transitions) is blocked on
    // Chain A (#36) -- timer server and logger_sup supervision tree.
    ("logger_olp", Expect::Ok),
];

#[derive(Debug, Clone, Copy)]
enum Expect {
    Ok,
    /// Reserved for future surfaces: when a new boot-critical module surfaces
    /// an opcode DREAM hasn't lowered yet, the entry lands as a `KnownGap`
    /// until the lowering arm follows. No entries currently use this; kept
    /// available for the next round.
    #[allow(dead_code)]
    KnownGap(&'static str),
}

#[test]
fn phase3_otp_boot_modules_lower_cleanly() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping: no OTP installation available");
        return;
    };

    let sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));
    for e in &ebins {
        sched.code_path_mut().add_pathz(e.clone());
    }

    let mut failures: Vec<String> = Vec::new();
    for (name, expect) in BOOT_CRITICAL_MODULES {
        let atom = erly_symbols::Atom::from_utf8(name.as_bytes()).expect("module atom");
        let outcome = sched
            .code_path()
            .resolve_module(&atom)
            .map_err(|error| error.to_string())
            .and_then(|resolved| {
                resolved.ok_or_else(|| format!("module {name} was not found on the OTP code path"))
            })
            .and_then(|resolved| {
                dreamvm_code_server::prepare_resolved_module(
                    &atom,
                    &resolved,
                    &dreamvm::build_bif_table(),
                )
                .map(|_| true)
                .map_err(|error| error.to_string())
            });
        match (expect, &outcome) {
            (Expect::Ok, Ok(true)) => {}
            (Expect::Ok, other) => {
                failures.push(format!(
                    "{name}: expected Ok(true), got {other:?} -- a loader regression"
                ));
            }
            (Expect::KnownGap(reason), Err(msg)) if msg.contains(reason) => {
                eprintln!("known gap: {name} -> {msg}");
            }
            (Expect::KnownGap(reason), other) => {
                failures.push(format!(
                    "{name}: known gap ({reason}) changed -- got {other:?}; \
                     update BOOT_CRITICAL_MODULES if the gap closed or a new \
                     surface appeared"
                ));
            }
        }
    }

    if !failures.is_empty() {
        panic!(
            "phase3 module-loadability smoke failed:\n  {}",
            failures.join("\n  ")
        );
    }
}
