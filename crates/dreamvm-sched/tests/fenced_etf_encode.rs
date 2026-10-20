//! Functional traversal evidence from the real selected ETF BIFs.
//!
//! Exact read-site counters prove payload access; source-opening counts alone
//! cannot do so because one qualified reader serves an entire traversal.
#![cfg(feature = "test-observability")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::storage_access_observation::{self, StorageAccessCounts};
use erly_etf::{BigInt, Sign, Term};
use std::sync::Arc;

fn run_size(term: &Term) -> (Term, StorageAccessCounts) {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let parsed =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fenced_etf_encode"))
            .unwrap();
    let lowered = dreamvm_ir::lower(&parsed, &bifs).unwrap();
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(lowered))
        .unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(
            scheduler.atom_table().intern("size").unwrap(),
            std::slice::from_ref(term),
        )
        .unwrap();
    let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    // Argument import, module loading and result projection lie outside this
    // bracket. Only the real BIF traversal can call the counted ETF read sites.
    storage_access_observation::reset();
    for _ in 0..10_000 {
        match scheduler.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                let reads = storage_access_observation::snapshot();
                return (dreamvm_etf::owned_to_etf(value).unwrap(), reads);
            }
            RunResult::Exception(exited, error) if exited == pid => panic!("sizing: {error:?}"),
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("sizing stopped VM")
            }
            _ => {}
        }
    }
    panic!("sizing exceeded its bounded scheduler drive")
}

fn size_result(width: usize) -> Term {
    Term::Integer(i32::try_from(width).unwrap())
}

#[test]
fn actual_binary_sizing_reads_no_payload_chunks() {
    for width in [1024, 1_048_576] {
        let term = Term::Binary(vec![0x5a; width]);
        let (size, reads) = run_size(&term);
        assert_eq!(size, size_result(erly_etf::encode_with_prefix(&term).len()));
        assert_eq!(reads.etf_binary_chunk_reads, 0);
        assert_eq!(reads.etf_bigint_limb_reads, 0);
    }
}

#[test]
fn actual_bigint_sizing_reads_only_its_high_limb() {
    for width in [1024, 65_536] {
        let term = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0x5a; width],
        });
        let (size, reads) = run_size(&term);
        assert_eq!(size, size_result(erly_etf::encode_with_prefix(&term).len()));
        assert_eq!(reads.etf_binary_chunk_reads, 0);
        assert_eq!(reads.etf_bigint_limb_reads, 1);
    }
}

#[test]
fn actual_map_scalar_sizing_covers_persistent_projection_without_payload_reads() {
    let term = Term::Map(
        (0..64)
            .map(|key| {
                let value = if key % 2 == 0 {
                    Term::Binary(vec![0x5a; 1024])
                } else {
                    Term::BigInt(BigInt {
                        sign: Sign::Positive,
                        digits: vec![0x5a; 1024],
                    })
                };
                (Term::Integer(key), value)
            })
            .collect(),
    );
    let (size, reads) = run_size(&term);
    assert_eq!(size, size_result(erly_etf::encode_with_prefix(&term).len()));
    assert_eq!(reads.etf_binary_chunk_reads, 0);
    assert_eq!(reads.etf_bigint_limb_reads, 32);
}
