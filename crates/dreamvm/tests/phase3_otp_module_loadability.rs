//! Durable smoke test: verify that the OTP boot-critical modules DREAM
//! relies on for Phase 3 / Phase 4 / Phase 5 can be lowered from their
//! shipped `.beam` files into DREAM's IR.
//!
//! Why a separate test (rather than rolling this into the phase3 probe):
//! the phase3 probe is the *empirical loop instrument* -- it surfaces one
//! issue at a time. A blanket "do these modules load?" smoke gives an
//! early-warning signal that something in the loader regressed before the
//! probe descends far enough to hit the missing module. The smoke also
//! pins which OTP modules DREAM expects to handle: when a future OTP
//! version introduces an opcode that breaks one of these loads, the smoke
//! fails specifically on that module instead of the failure showing up as
//! a confusing `undef` inside a longer chain.
//!
//! Runs by default and skips cleanly when the mise-pinned OTP install is
//! absent (the eprintln + early `return` arm). On dev boxes and CI runners
//! that have run `mise install`, this test gates against loader
//! regressions in `BOOT_CRITICAL_MODULES` -- a net the `#[ignore]`'d
//! phase3 probe cannot provide. Run it directly:
//!
//! ```sh
//! cargo test -p dreamvm --test phase3_otp_module_loadability -- --nocapture
//! ```

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_sched::Scheduler;

/// The `mise`-pinned OTP install root. Returns `None` when not installed --
/// the calling test prints a skip notice and returns cleanly.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/28.3");
    root.is_dir().then_some(root)
}

/// Modules that MUST load cleanly for Phase 3's empirical boot loop to make
/// progress. Each entry is `(name, expected_outcome)` where `Ok` means
/// `ensure_module_loaded` returns `Ok(true)`; `KnownGap(reason)` is a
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
    // `prim_file.beam` previously fenced on `bs_get_binary2`; with that
    // landed (iter 17b), the next surface is `nif_start` -- the BIF /
    // NIF-stub entry-point marker. DREAM does not load NIFs so the
    // implementation will be a no-op opcode, but it stays a KnownGap
    // until that lowering arm lands. The boot path never executes
    // prim_file.beam's bodies (DREAM's `prim_file:*` are BIFs), so
    // this is a regression net rather than a boot blocker.
    ("prim_file", Expect::KnownGap("nif_start")),
    // iter 17b unblocked `erlang.beam` -- it used `bs_get_binary2`
    // (plus a handful of already-supported ops). Pin the loader green
    // here too; a future opcode regression in the erts erlang module
    // will fail the smoke loudly.
    ("erlang", Expect::Ok),
    // iters 24-25: `bs_get_utf8` + `bs_get_utf16` IR + interp landed.
    // `unicode.beam` (the UTF-decoding workhorse) still fences on
    // `bs_get_utf32`, the final surface in the UTF segment family. Tracked
    // here so an opcode regression on the utf8/utf16 surfaces fires loudly.
    ("unicode", Expect::KnownGap("bs_get_utf32")),
];

#[derive(Debug, Clone, Copy)]
enum Expect {
    Ok,
    KnownGap(&'static str),
}

#[test]
fn phase3_otp_boot_modules_lower_cleanly() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    let lib = otp_root.join("lib");
    let mut ebins: Vec<PathBuf> = std::fs::read_dir(&lib)
        .expect("read lib dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    for e in &ebins {
        sched.code_path_mut().add_pathz(e.clone());
    }

    let mut failures: Vec<String> = Vec::new();
    for (name, expect) in BOOT_CRITICAL_MODULES {
        let atom = sched.atom_table().intern(name).expect("intern");
        let outcome = sched.ensure_module_loaded(&atom);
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
