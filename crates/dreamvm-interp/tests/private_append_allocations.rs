//! Allocation regression for the `private_append` binary-construction path.

use std::alloc::System;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ActivatedExecutionModule, CodeServer};
use dreamvm_interp::{LatencyPolicy, call_function_with_policy};
use dreamvm_ir::lower;
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Term, VmIdentityDomain};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, Stats, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

struct WritableBinary {
    module: Arc<ActivatedExecutionModule>,
    bif_table: BifTable,
    build: AtomIndex,
}

impl WritableBinary {
    fn new() -> Self {
        let atom_table = Arc::new(AtomTable::default());
        let bif_table = BifTable::new();
        let repr =
            parse_beam(dreamvm_test_fixtures::fixture_bytes("writable_binary")).expect("fixture");
        let module = Arc::new(lower(&repr, &bif_table).expect("lower fixture"));
        let module = CodeServer::new(VmIdentityDomain::new(), Arc::clone(&atom_table))
            .activate_default_direct(module)
            .expect("activate fixture in its exact VM");
        let build = atom_table.intern("build").expect("build atom");
        Self {
            module,
            bif_table,
            build,
        }
    }

    fn run(&self, count: i64) -> Term {
        call_function_with_policy::<LatencyPolicy>(
            &self.module,
            self.build.clone(),
            &[Term::int(count)],
            &self.bif_table,
        )
        .expect("writable_binary:build/1")
    }

    fn measured_run(&self, count: i64) -> (Stats, Term) {
        let region = Region::new(GLOBAL);
        let result = self.run(count);
        (region.change(), result)
    }
}

#[test]
fn private_append_does_not_allocate_a_dead_register_placeholder() {
    let fixture = WritableBinary::new();
    // Warm process-local and allocator state before taking snapshots.
    let _ = fixture.run(8);

    let (empty, empty_result) = fixture.measured_run(0);
    let (one, one_result) = fixture.measured_run(1);
    let (eight, eight_result) = fixture.measured_run(8);

    assert_eq!(empty_result, Term::binary(Vec::new()));
    assert_eq!(one_result, Term::binary(vec![0]));
    assert_eq!(eight_result, Term::binary((0..8).collect()));

    // Module/process setup is constant and intentionally cancels against the
    // zero-append run. Each private append currently needs four allocations
    // for activated dispatch and ordinary call/result machinery. The former
    // boxed-empty-binary register sentinel added two more allocations per
    // append (six total).
    // Use an upper bound so a later improvement remains welcome while
    // reintroducing an allocating placeholder fails this regression.
    let one_append_allocations = one
        .allocations
        .checked_sub(empty.allocations)
        .expect("one append must not allocate less than the constant setup");
    assert!(
        one_append_allocations <= 4,
        "one private append allocated {one_append_allocations} times beyond setup; \
         the dead-register placeholder must remain allocation-free"
    );

    let eight_append_allocations = eight
        .allocations
        .checked_sub(empty.allocations)
        .expect("eight appends must not allocate less than the constant setup");
    assert!(
        eight_append_allocations <= 8 * 4,
        "eight private appends allocated {eight_append_allocations} times beyond setup; \
         the dead-register placeholder must remain allocation-free"
    );
}
