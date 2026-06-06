//! Isolated active-mode socket delivery probe.
//!
//! Tests that gen_tcp:accept + {active, once} + {tcp, ...} delivery works
//! end-to-end in the DREAM scheduler, without the inets complexity.
//!
//! This is the minimal reproduction case for inets step 4 failures:
//! if this probe fails, the active-mode socket delivery mechanism is broken.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{BootExecutor, Scheduler};
use erly_symbols::Atom;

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
fn tcp_active_once_probe() {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("tcp_active_once_probe");
    preload_bytes(&mut sched, "tcp_active_once_probe", probe_bytes);

    // Tokio runtime required for gen_tcp:listen/connect/accept/setopts.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.handle().enter();

    let script = BootScript {
        name: "tcp_active_once_probe".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("tcp_active_once_probe"),
            function: atom("run"),
            args: vec![],
        })],
    };

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(10_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "tcp_active_once_probe failed: {e}\n\
             This indicates active-mode socket delivery is broken in the scheduler."
        );
    }
}
