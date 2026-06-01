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
//! `#[ignore]`d for the same reason as the phase3 probe: it depends on the
//! mise-pinned OTP install being present (CI provisions it). Run with:
//!
//! ```sh
//! cargo test -p dreamvm --test phase3_otp_module_loadability -- --ignored --nocapture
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
    ("erlang", Expect::KnownGap("bs_get_binary2")),
];

#[derive(Debug, Clone, Copy)]
enum Expect {
    Ok,
    KnownGap(&'static str),
}

#[test]
#[ignore = "requires mise OTP 28.3 install; run with --ignored"]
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
