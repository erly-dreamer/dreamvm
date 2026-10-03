//! Bounded `erlang:length/1` continuation contract.
//!
//! OTP's `erts_trapping_length_1` (`erts/emulator/beam/erl_bif_guard.c`) walks
//! at most `ERTS_BIF_REDS_LEFT(p) * 16` cons cells per activation, charges
//! `(cells walked) / 16` and, on a non-`[]` final tail, raises `badarg` naming
//! the ORIGINAL list -- `reg[live+2]` in the `i_length` opcode, kept live
//! across every slice precisely so the error can name it.

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifStep, YieldingBuildTarget, YieldingEquality,
    YieldingListCell, YieldingMapSnapshotId, YieldingMapSnapshotStep, YieldingResumeContext,
    YieldingResumeDestination, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::{ExecutionWord, RegionSetResidentListCell};
use erly_etf::Term;
use std::num::NonZeroU64;
#[path = "support/selected_bif.rs"]
mod selected_bif;

const CELLS_PER_REDUCTION: i64 = 16;
const REDUCTIONS_PER_SLICE: i64 = 4_000;
const CELLS_PER_SLICE: i64 = CELLS_PER_REDUCTION * REDUCTIONS_PER_SLICE;

fn list_of(cells: i64, tail: Term) -> Term {
    Term::List {
        elements: (0..cells)
            .rev()
            .map(|n| {
                if let Ok(byte) = u8::try_from(n) {
                    Term::SmallInteger(byte)
                } else {
                    Term::Integer(i32::try_from(n).expect("fixture cell"))
                }
            })
            .collect(),
        tail: Box::new(tail),
    }
}

struct Destination {
    resident: selected_bif::Resident,
    slots: Vec<(NonZeroU64, Option<ExecutionWord>)>,
    result: Option<Term>,
    badarg_original: Option<Term>,
    nil: ExecutionWord,
}
impl Destination {
    fn retain(&mut self, word: ExecutionWord) -> YieldingRootId {
        for (index, (generation, slot)) in self.slots.iter_mut().enumerate() {
            if slot.is_none() {
                *generation = NonZeroU64::new(generation.get().checked_add(1).unwrap()).unwrap();
                *slot = Some(word);
                return YieldingRootId::from_resident_parts(NonZeroU64::MIN, index, *generation);
            }
        }
        let index = self.slots.len();
        self.slots.push((NonZeroU64::MIN, Some(word)));
        YieldingRootId::from_resident_parts(NonZeroU64::MIN, index, NonZeroU64::MIN)
    }
    fn index(&self, root: YieldingRootId) -> Result<usize, YieldingResumeFailure> {
        let (wrapper, index, generation) = root.resident_parts();
        if wrapper != NonZeroU64::MIN
            || !self
                .slots
                .get(index)
                .is_some_and(|(expected, word)| *expected == generation && word.is_some())
        {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(index)
    }
    fn occupied(&self) -> usize {
        self.slots.iter().filter(|(_, word)| word.is_some()).count()
    }
}
impl YieldingResumeDestination for Destination {
    fn pop_list_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure> {
        let index = self.index(source)?;
        let mut cursor = self.slots[index].1.unwrap();
        let mut head = self.nil;
        let kind = self
            .resident
            .owner
            .project_owner_list_cell_into(&mut cursor, &mut head)
            .map_err(|_| YieldingResumeFailure::Projection)?;
        match kind {
            RegionSetResidentListCell::Nil => Ok(YieldingListCell::Nil),
            RegionSetResidentListCell::Improper => Ok(YieldingListCell::Improper),
            RegionSetResidentListCell::Cons => {
                self.slots[index].1 = Some(cursor);
                Ok(YieldingListCell::Cons {
                    head: self.retain(head),
                })
            }
        }
    }
    fn retain_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        let index = self.index(source)?;
        Ok(self.retain(self.slots[index].1.unwrap()))
    }
    fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        let index = self.index(root)?;
        self.slots[index].1 = None;
        Ok(())
    }
    fn install_term_plan(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        local_roots: &[YieldingRootId],
        target: YieldingBuildTarget,
    ) -> Result<(), YieldingResumeFailure> {
        assert!(local_roots.is_empty(), "length result is rootless");
        assert_eq!(target, YieldingBuildTarget::Return);
        let original_len = self.resident.words.len();
        let occupied = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, (_, word))| word.map(|word| (index, word)))
            .collect::<Vec<_>>();
        self.resident
            .words
            .extend(occupied.iter().map(|(_, word)| *word));
        let word = self.resident.install(plan, &[]);
        for (offset, (index, _)) in occupied.iter().enumerate() {
            self.slots[*index].1 = Some(self.resident.words[original_len + offset]);
        }
        self.resident.words.truncate(original_len);
        self.result = Some(self.resident.project(word));
        Ok(())
    }
    fn install_length_badarg(
        &mut self,
        original: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        let index = self.index(original)?;
        self.badarg_original = Some(self.resident.project(self.slots[index].1.unwrap()));
        Ok(())
    }
    fn tuple_arity(
        &mut self,
        _tuple: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn retain_tuple_element(
        &mut self,
        _tuple: YieldingRootId,
        _index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn roots_equal(
        &mut self,
        _left: YieldingRootId,
        _right: YieldingRootId,
        _relation: YieldingEquality,
    ) -> Result<bool, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn binary_len(
        &mut self,
        _root: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn copy_binary_window(
        &mut self,
        _root: YieldingRootId,
        _start: usize,
        _destination: &mut [u8],
    ) -> Result<bool, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn small_integer(
        &mut self,
        _root: YieldingRootId,
    ) -> Result<Option<i64>, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn install_map_snapshot_step(
        &mut self,
        _snapshot: YieldingMapSnapshotId,
        _accumulator: YieldingRootId,
    ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn install_return_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
}

fn dispatch_length(original: &Term) -> (Destination, Box<dyn YieldingBifContinuation>) {
    let (mut resident, outcome) = selected_bif::dispatch(
        &dreamvm_bif_erlang::BifTable::new(),
        "erlang",
        "length",
        std::slice::from_ref(original),
    );
    let selected_bif::Dispatch::Yielding(start) = outcome else {
        panic!("selected length admits its roots");
    };
    assert_eq!(start.root_seed_count(), 2);
    assert_eq!(start.map_snapshot_seed_count(), 0);
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
        let nil = builder.nil()?;
        builder.select_result(nil)
    })
    .expect("nil plan");
    let nil = resident.install(plan, &[]);
    let mut destination = Destination {
        resident,
        slots: Vec::new(),
        result: None,
        badarg_original: None,
        nil,
    };
    let roots = (0..start.root_seed_count())
        .map(|index| {
            let YieldingRootSeed::Argument(argument) =
                start.root_seed(index).expect("declared seed")
            else {
                panic!("length retains its original argument twice");
            };
            destination.retain(destination.resident.words[argument])
        })
        .collect::<Vec<_>>();
    let continuation = start
        .bind(&roots, &[])
        .expect("exact selected length roots");
    assert_eq!(destination.occupied(), 2);
    (destination, continuation)
}

fn resume(
    destination: &mut Destination,
    continuation: &mut dyn YieldingBifContinuation,
) -> YieldingBifStep {
    continuation
        .resume(&mut YieldingResumeContext::new(destination))
        .expect("valid selected roots")
}

#[test]
fn length_yields_only_past_one_otp_slice() {
    for (cells, yielding) in [(CELLS_PER_SLICE, false), (CELLS_PER_SLICE + 1, true)] {
        let (mut destination, mut continuation) = dispatch_length(&list_of(cells, Term::Nil));
        assert_eq!(
            matches!(
                resume(&mut destination, continuation.as_mut()),
                YieldingBifStep::Yielded { .. }
            ),
            yielding
        );
    }
}

#[test]
fn length_charges_exactly_one_reduction_per_sixteen_cells_across_slices() {
    let cells = CELLS_PER_SLICE * 2 + 173;
    let (mut destination, mut continuation) = dispatch_length(&list_of(cells, Term::Nil));
    let mut charged = 0_i64;
    let mut slices = 0;
    loop {
        slices += 1;
        match resume(&mut destination, continuation.as_mut()) {
            YieldingBifStep::Yielded { reductions } => {
                assert_eq!(reductions, REDUCTIONS_PER_SLICE as u32);
                charged += i64::from(reductions);
                assert_eq!(destination.occupied(), 2);
            }
            YieldingBifStep::Complete { reductions } => {
                charged += i64::from(reductions);
                break;
            }
            _ => panic!("length does not schedule an asynchronous trap"),
        }
        assert!(slices < 4, "bounded length continuation");
    }
    assert_eq!(slices, 3);
    assert_eq!(destination.result, Some(Term::Integer(cells as i32)));
    assert_eq!(charged, cells / CELLS_PER_REDUCTION);
}

fn assert_real_error_frame(original: &Term) {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("fairness_length")
        .expect("committed real length fixture");
    let exception = harness
        .call("fairness_length", "measure", std::slice::from_ref(original))
        .expect_exception();
    let (class, _, reason, stack) = exception.into_parts();
    assert_eq!(class, dreamvm_error::Class::Error);
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).unwrap(),
        selected_bif::atom("badarg")
    );
    let stack = dreamvm_etf::owned_to_etf(stack).expect("owned exception stack");
    let Term::List { ref elements, .. } = stack else {
        panic!("nonempty exception stack");
    };
    let Term::Tuple(ref frame) = elements[0] else {
        panic!("BIF frame");
    };
    assert_eq!(frame[0], selected_bif::atom("erlang"));
    assert_eq!(frame[1], selected_bif::atom("length"));
    assert_eq!(
        frame[2],
        Term::List {
            elements: vec![original.clone()],
            tail: Box::new(Term::Nil)
        }
    );
    let Term::List { ref elements, .. } = frame[3] else {
        panic!("EEP-54 frame info");
    };
    assert!(
        elements.iter().any(|entry| matches!(entry,
        Term::Tuple(fields) if fields.first() == Some(&selected_bif::atom("error_info")))),
        "a genuine BIF fault carries EEP-54 error_info"
    );
}

#[test]
fn length_over_a_long_improper_list_raises_badarg_naming_the_original_list() {
    let original = list_of(CELLS_PER_SLICE + 32, selected_bif::atom("not_a_list"));
    let (mut destination, mut continuation) = dispatch_length(&original);
    assert!(matches!(
        resume(&mut destination, continuation.as_mut()),
        YieldingBifStep::Yielded { .. }
    ));
    assert!(matches!(
        resume(&mut destination, continuation.as_mut()),
        YieldingBifStep::Complete { .. }
    ));
    assert_eq!(destination.badarg_original, Some(original.clone()));
    assert_real_error_frame(&original);
}

#[test]
fn a_short_improper_list_faults_with_the_same_frame_without_yielding() {
    let original = list_of(3, selected_bif::atom("not_a_list"));
    let (mut destination, mut continuation) = dispatch_length(&original);
    assert!(matches!(
        resume(&mut destination, continuation.as_mut()),
        YieldingBifStep::Complete { .. }
    ));
    assert_eq!(destination.badarg_original, Some(original.clone()));
    assert_real_error_frame(&original);
}
