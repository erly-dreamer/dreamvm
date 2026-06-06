//! Tests active-mode socket delivery when OTP ebin dirs are on the code path.
//!
//! If this test fails but tcp_two_active_sockets_probe passes,
//! the issue is with loading OTP modules affecting socket delivery.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{BootExecutor, Scheduler};
use erly_symbols::Atom;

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

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    struct L<'a>(&'a AtomTable);
    impl AtomLowerer for L<'_> {
        fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(a.as_str()).expect("atom table cap")
        }
    }
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &L(sched.atom_table()), &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module));
}

#[test]
fn tcp_active_with_otp_path() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };

    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!otp_ebins.is_empty(), "expected ebin dirs");

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());

    // Add OTP ebin dirs to the code path (same as inets probe does).
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("tcp_two_active_sockets_probe");
    preload_bytes(&mut sched, "tcp_two_active_sockets_probe", probe_bytes);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.handle().enter();

    let script = BootScript {
        name: "tcp_active_with_otp_path".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("tcp_two_active_sockets_probe"),
            function: atom("run"),
            args: vec![],
        })],
    };

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(5_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "tcp_active_with_otp_path failed: {e}\n\
             Adding OTP code path breaks active-mode socket delivery.\n\
             This reproduces the inets probe step 4 failure."
        );
    }
}
