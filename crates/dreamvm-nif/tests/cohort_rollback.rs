#![forbid(unsafe_code)]

//! `with_encoded_eval_args` is all-or-nothing: a failed or panicking encode
//! leaves the target heap, its binaries, its resource custody, and the caller's
//! roots as they were.

use std::panic::{AssertUnwindSafe, catch_unwind};

use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_heap::cold_resources::{SharedColdResourceTable, alloc_cold_handle_in_heap};
use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_nif::core_codec::{EvalArgs, INLINE_EVAL_ARITY};
use dreamvm_nif::imports::ImportArgBuilder;
use dreamvm_nif::{
    BeamDecode, BeamEncode, Bytes, CoreEncodeError, Resource, TermSink, TurnByteScratch,
    TurnDecoder, with_encoded_eval_args,
};

const UNTOUCHED: [RawWord; INLINE_EVAL_ARITY] = [RawWord::small(77); INLINE_EVAL_ARITY];

struct Panics;

impl BeamEncode for Panics {
    fn encode_beam<S: TermSink>(&self, _sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        panic!("encoder failed")
    }
}

/// Encodes `C` but declares `ARITY` arguments.
struct Declares<const ARITY: usize, C>(C);

impl<const ARITY: usize, C: EvalArgs> EvalArgs for Declares<ARITY, C> {
    fn arity(&self) -> usize {
        ARITY
    }

    fn encode_cohort<S: TermSink>(
        &self,
        sink: &mut S,
        out: &mut [RawWord],
    ) -> Result<usize, CoreEncodeError> {
        if out.len() < self.0.arity() {
            return Ok(self.0.arity());
        }
        self.0.encode_cohort(sink, out)
    }

    fn encode_into_import_builder(
        &self,
        builder: &mut ImportArgBuilder<'_>,
    ) -> Result<(), CoreEncodeError> {
        self.0.encode_into_import_builder(builder)
    }
}

struct Fixture {
    atoms: AtomTable,
    table: SharedColdResourceTable,
    owner: RegionOwner,
    live_binary: RawWord,
}

/// The reversible state of a heap.
#[derive(Debug, PartialEq)]
struct Snapshot {
    young: Vec<RawWord>,
    young_len: usize,
    young_capacity: usize,
    binaries: usize,
    binary_bytes: usize,
    custody: usize,
    needs_gc: bool,
}

impl Fixture {
    /// A heap of `young` words that already holds a live off-heap binary and a
    /// live resource term, and collects once more binaries arrive.
    fn new(young: usize) -> Self {
        let table = SharedColdResourceTable::new();
        let live = table.alloc_resource(1_u32);
        let mut owner = RegionOwner::with_capacity(young, 16);
        let (live_binary, _) = owner
            .with_heap_mut(|heap| {
                alloc_cold_handle_in_heap(heap, &live);
                alloc_binary_raw(heap, &[9; 100])
            })
            .unwrap();
        owner.bin_vheap_limit = owner.bin_vheap_young;
        Self {
            atoms: AtomTable::with_bootstrap(),
            table,
            owner,
            live_binary,
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            young: self.owner.young[..self.owner.young_top].to_vec(),
            young_len: self.owner.young.len(),
            young_capacity: self.owner.young.capacity(),
            binaries: self.owner.offheap_bin_count(),
            binary_bytes: self.owner.bin_vheap_young,
            custody: self.owner.cold.len(),
            needs_gc: self.owner.needs_gc,
        }
    }

    fn encode<C: EvalArgs>(
        &mut self,
        cohort: &C,
        out: &mut [RawWord; INLINE_EVAL_ARITY],
    ) -> Result<usize, CoreEncodeError> {
        with_encoded_eval_args(
            cohort,
            &mut self.owner,
            &self.atoms,
            Some(&self.table),
            None,
            "nonode@nohost",
            0,
            |_, roots| {
                out[..roots.len()].copy_from_slice(roots);
                Ok(roots.len())
            },
        )
    }

    #[track_caller]
    fn assert_rolls_back<C: EvalArgs>(&mut self, cohort: &C, expected: Option<CoreEncodeError>) {
        let before = self.snapshot();
        let mut out = UNTOUCHED;
        let outcome = catch_unwind(AssertUnwindSafe(|| self.encode(cohort, &mut out)));
        assert_eq!(outcome.ok().map(Result::unwrap_err), expected);
        assert_eq!(self.snapshot(), before);
        assert_eq!(out, UNTOUCHED);
        self.owner
            .with_turn_read(self.live_binary, |read, binary| {
                assert_eq!(read_binary(read, binary).unwrap().as_slice(), [9; 100]);
            })
            .unwrap();
    }
}

fn parts() -> (Bytes, Resource<u64>) {
    (
        Bytes::from(vec![5; 200]),
        Resource::new_unregistered(42_u64),
    )
}

#[test]
fn a_failed_argument_rolls_back_earlier_binaries_and_resources() {
    // The small heap spills into overflow scratch before the failure.
    for young in [256, 8] {
        let mut fixture = Fixture::new(young);
        let (bytes, resource) = parts();
        let cohort = (bytes, resource, vec![1_i64; 32], f64::NAN);
        fixture.assert_rolls_back(&cohort, Some(CoreEncodeError::NonFiniteFloat));
        // Besides the fixture's own resource, only the Rust handle holds a slot.
        assert_eq!(fixture.table.live_count(), 2);
        drop(cohort);
        assert_eq!(fixture.table.live_count(), 1);
    }
}

#[test]
fn a_panicking_argument_rolls_back_during_the_unwind() {
    for young in [256, 8] {
        let mut fixture = Fixture::new(young);
        let (bytes, resource) = parts();
        fixture.assert_rolls_back(&(bytes, resource, vec![1_i64; 32], Panics), None);
    }
}

#[test]
fn a_root_count_other_than_the_declared_arity_is_refused() {
    let mut fixture = Fixture::new(256);
    let limit = Some(CoreEncodeError::SystemLimit);
    fixture.assert_rolls_back(&Declares::<3, _>(parts()), limit);
    fixture.assert_rolls_back(&Declares::<1, _>(parts()), limit);
    fixture.assert_rolls_back(&Declares::<17, _>(parts()), limit);
}

#[test]
fn a_quota_refusal_rolls_back_what_the_quota_admitted() {
    for young in [256, 8] {
        let mut fixture = Fixture::new(young);
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 1024,
            ..IsolateMemoryQuota::default()
        });
        let (bytes, resource) = parts();
        let cohort = (bytes, resource, vec![1_i64; 32], Bytes::from(vec![6; 2048]));
        with_isolate_quota(Some(&quota), || {
            fixture.assert_rolls_back(&cohort, Some(CoreEncodeError::SystemLimit));
        });
        // The same cohort encodes without the quota.
        assert_eq!(fixture.encode(&cohort, &mut { UNTOUCHED }), Ok(4));
    }
}

#[test]
fn a_cohort_encodes_after_a_rollback_and_publishes_absorbed_roots() {
    // The fixture's terms, the binary, and the resource fill the young heap, so
    // the list spills.
    let mut fixture = Fixture::new(8);
    let (bytes, resource) = parts();
    fixture.assert_rolls_back(
        &(bytes.clone(), f64::INFINITY),
        Some(CoreEncodeError::NonFiniteFloat),
    );
    let before = fixture.snapshot();
    let mut out = UNTOUCHED;
    let list = vec![bytes.clone(), Bytes::from(vec![4; 10])];
    let cohort = (bytes, resource, list.clone(), 3_i64);
    assert_eq!(fixture.encode(&cohort, &mut out), Ok(4));
    assert_eq!(out[4..], UNTOUCHED[4..]);
    assert_eq!(out[3].as_small(), Some(3));
    let after = fixture.snapshot();
    assert!(
        after.young_len > before.young_len,
        "only absorbing a spill grows the young heap"
    );
    assert!(out[..4].iter().all(|root| root.as_overflow_ref().is_none()));
    assert_eq!(after.binaries, before.binaries + 2);
    assert_eq!(after.custody, before.custody + 1);
    assert!(
        after.needs_gc,
        "the new binaries crossed the collection limit"
    );
    let Fixture { atoms, owner, .. } = &fixture;
    owner
        .with_turn_read(out[0], |read, binary| {
            assert_eq!(read_binary(read, binary).unwrap().as_slice(), [5; 200]);
        })
        .unwrap();
    owner
        .with_turn_read(out[2], |read, root| {
            let scratch = TurnByteScratch::new();
            let decoder = TurnDecoder::new(read, atoms, &scratch);
            assert_eq!(Vec::<Bytes>::decode_beam(&decoder, root), Ok(list));
        })
        .unwrap();
}
